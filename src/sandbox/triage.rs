//! Triage confines writes to its worktree and scratch and hides GitHub credentials.
//! A read-only mount still allows `connect` to a host Unix socket, so each
//! launch also loads a seccomp filter that refuses those sockets.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use super::{
    Binds, Environment, Launch, codex_release, find_bwrap, has_package_manifest, node_into,
    resolve_binary, system_binds,
};
use crate::config::triage::ReadTokenFiles;
use crate::git::Git;
use crate::harness::Harness;

/// A missing capability permits the documented fallback. Once the capability
/// probe succeeds, errors constructing or starting the real sandbox fail closed.
pub(crate) fn available() -> Result<Option<PathBuf>> {
    let Some(bwrap) = find_bwrap() else {
        crate::progress::step(
            "warning: Triage sandbox unavailable: bwrap is not on PATH; running without filesystem isolation",
        );
        return Ok(None);
    };
    let mut command = Command::new(&bwrap);
    command.args(["--unshare-user", "--ro-bind", "/", "/"]);
    let probe = probe(command)?;
    if probe.status.success() {
        return Ok(Some(bwrap));
    }
    let diagnostic = String::from_utf8_lossy(&probe.stderr)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let reason = diagnostic.strip_prefix("bwrap: ").unwrap_or(&diagnostic);
    ensure!(
        [
            "Creating new namespace failed",
            "No permissions to create new namespace",
            "No permissions to creating new namespace",
            "unshare user ns:",
            "setting up uid map:",
            "setting up gid map:",
        ]
        .into_iter()
        .any(|reported| reason.starts_with(reported)),
        "Triage sandbox failed to start ({}): {diagnostic}",
        probe.status,
    );
    crate::progress::step(format_args!(
        "warning: Triage sandbox unavailable: Bubblewrap could not start with Linux user namespaces ({} {diagnostic}); running without filesystem isolation",
        probe.status
    ));
    Ok(None)
}

/// Copy the ordinary login and keep the network, but enforce the filesystem scope on
/// every launch, a Resume included. Trial sandbox opt-outs do not apply.
pub(crate) fn prepare(
    launch: &Git,
    worktree: &Path,
    harness: Harness,
    bwrap: &Path,
    read_machine: bool,
    read_token_files: &ReadTokenFiles,
) -> Result<Launch> {
    let program = resolve_binary(harness.name())?;
    let user_home = crate::config::home()
        .context("Triage sandbox failed to prepare its writable Harness home")?;
    let host_credentials = if read_machine {
        Some(HostCredentials {
            stores: configured_git_stores(launch, &user_home)?,
            token_files: read_token_files.paths().collect(),
        })
    } else {
        None
    };
    prepare_around(
        worktree,
        harness,
        bwrap,
        program,
        &user_home,
        host_credentials,
    )
}

/// [`prepare`] once its host lookups are made: `bwrap`, the Harness's
/// `program`, and the `user_home` whose logins the private home copies.
fn prepare_around(
    worktree: &Path,
    harness: Harness,
    bwrap: &Path,
    program: PathBuf,
    user_home: &Path,
    host_credentials: Option<HostCredentials>,
) -> Result<Launch> {
    let worktree = worktree.canonicalize()?;
    let read_machine = host_credentials.is_some();
    let mut binds = Binds::default();
    let mut environment = Environment::default();
    if read_machine {
        let root = Path::new("/");
        binds.read_only(root, root);
    } else {
        system_binds(&mut binds);
        if let Ok(resolver) = Path::new("/etc/resolv.conf").canonicalize() {
            binds.read_only(&resolver, &resolver);
        }
        let skills = crate::skills::written_out()?;
        binds.read_only(&skills, &skills);
        bind_harness(harness, &program, &mut binds, &mut environment)?;
    }
    binds.read_write(&worktree, &worktree);
    let tmp = if let Some(tmp) = crate::scratch::sandbox_temp()? {
        binds.read_write(&tmp, &tmp);
        tmp
    } else {
        let tmp = worktree.join(".thirdshift-tmp");
        fs::create_dir(&tmp)?;
        tmp
    };
    if !read_machine {
        bind_git_history(&worktree, &tmp, &mut binds)?;
    }
    let mut argv = Vec::new();
    binds.argv(&mut argv);
    argv.extend(
        [
            "--unshare-user",
            "--unshare-pid",
            "--unshare-ipc",
            "--proc",
            "/proc",
            "--remount-ro",
            "/proc",
            "--dev",
            "/dev",
            "--die-with-parent",
            "--new-session",
            "--cap-drop",
            "ALL",
        ]
        .map(OsString::from),
    );
    let github_config = tmp.join("github-config");
    fs::create_dir(&github_config)?;
    read_only_tmpfs(&mut argv, &github_config);
    let mut launch = Launch {
        argv,
        env: Vec::new(),
        program,
        prefix: Vec::new(),
        stderr: None,
        seccomp: Some(host_socket_filter()?),
        credential_masks: host_credentials
            .map(|credentials| CredentialMasks::new(credentials, user_home, &tmp))
            .transpose()?,
    };
    launch.set_env("TMPDIR", &tmp);
    launch.set_env("GH_CONFIG_DIR", &github_config);
    launch.set_env("GH_PROMPT_DISABLED", "1");
    if !read_machine {
        launch.set_env("PATH", environment.path());
    }
    prepare_home(
        &mut launch,
        &tmp.join("home"),
        user_home,
        harness,
        read_machine,
    )
    .context("Triage sandbox failed to prepare its writable Harness home")?;
    let mut probe_command = Command::new(bwrap);
    probe_command.current_dir(&worktree);
    launch.sandbox_arguments(&mut probe_command)?;
    let probe = probe(probe_command)?;
    ensure!(
        probe.status.success(),
        "Triage sandbox failed to start ({}): {}",
        probe.status,
        String::from_utf8_lossy(&probe.stderr).trim(),
    );
    Ok(launch)
}

fn probe(mut command: Command) -> Result<std::process::Output> {
    command.args(["--", "/bin/true"]);
    crate::process::output_until(
        &mut command,
        None,
        crate::process::Control {
            name: "Triage sandbox startup check",
            interruption: crate::process::Interruption::Ordinary,
            stop: &|child| crate::process::stop(child, &[libc::SIGTERM, libc::SIGKILL]),
        },
        Instant::now() + Duration::from_secs(5),
        &|| Ok(()),
    )
    .context("Triage sandbox failed to start")
}

fn bind_harness(
    harness: Harness,
    program: &Path,
    binds: &mut Binds,
    environment: &mut Environment,
) -> Result<()> {
    // npm installs the entry point alongside its package and native helpers.
    let package = program.ancestors().skip(1).find(|parent| {
        has_package_manifest(parent)
            && parent
                .components()
                .any(|part| part.as_os_str() == "node_modules")
    });
    let release = codex_release(program).filter(|_| harness == Harness::Codex);
    let install = package.or(release).unwrap_or(program);
    binds.read_only(install, install);
    node_into(program, binds, environment)
}

/// A linked worktree's .git points outside its checkout. Expose the worktree's
/// index, refs and objects for read-only Git commands without its host config.
fn bind_git_history(worktree: &Path, tmp: &Path, binds: &mut Binds) -> Result<()> {
    let git = Git::new(worktree);
    let checkout = git.checkout_location()?;
    for (directory, entries) in [
        (
            &checkout.admin,
            &["HEAD", "commondir", "gitdir", "index"][..],
        ),
        (
            &checkout.common,
            &["objects", "refs", "packed-refs", "reftable", "shallow"][..],
        ),
    ] {
        for entry in entries {
            let path = directory.join(entry);
            binds.read_only(&path, &path);
        }
    }

    let config = tmp.join("git-config");
    let object_format = git.run(&["rev-parse", "--show-object-format"])?;
    let ref_format = git.run(&["rev-parse", "--show-ref-format"])?;
    let mut contents = String::from("[core]\n\trepositoryformatversion = 1\n[extensions]\n");
    if object_format == "sha256" {
        contents.push_str("\tobjectFormat = sha256\n");
    }
    if ref_format == "reftable" {
        contents.push_str("\trefStorage = reftable\n");
    }
    fs::write(&config, contents)?;
    if let Some(repo) = git
        .run_optional(&["config", "--local", "--get", "remote.origin.url"])?
        .as_deref()
        .and_then(crate::issue::Repo::of_origin)
    {
        git.run(&[
            "config",
            "--file",
            config.to_str().context("Git config path is not UTF-8")?,
            "remote.origin.url",
            &format!("https://github.com/{}.git", repo.slug()),
        ])?;
    }
    binds.read_only(&config, &checkout.common.join("config"));
    Ok(())
}

fn read_only_tmpfs(argv: &mut Vec<OsString>, path: &Path) {
    argv.extend([
        "--tmpfs".into(),
        path.into(),
        "--remount-ro".into(),
        path.into(),
    ]);
}

/// Inspect helper configuration as data. No credential helper is started.
fn configured_git_stores(git: &Git, home: &Path) -> Result<Vec<PathBuf>> {
    let helpers = git
        .run_optional(&[
            "config",
            "--null",
            "--get-regexp",
            r"^credential(\..*)?\.helper$",
        ])?
        .unwrap_or_default();
    Ok(helpers
        .split('\0')
        .filter_map(|entry| entry.split_once('\n'))
        .filter_map(|(_, helper)| shlex::split(helper))
        .filter_map(|words| {
            let (program, args) = words.split_first()?;
            if program != "store" && Path::new(program).file_name()? != "git-credential-store" {
                return None;
            }
            let mut args = args.iter();
            while let Some(arg) = args.next() {
                let path = if arg == "--file" {
                    args.next()?.as_str()
                } else if let Some(path) = arg.strip_prefix("--file=") {
                    path
                } else {
                    continue;
                };
                return Some(
                    crate::config::expand_home(path, home).unwrap_or_else(|| git.dir().join(path)),
                );
            }
            None
        })
        .collect())
}

#[derive(Clone, Default)]
struct HostCredentials {
    stores: Vec<PathBuf>,
    token_files: Vec<PathBuf>,
}

#[derive(Clone)]
pub(super) struct CredentialMasks {
    paths: HostCredentials,
    blank: PathBuf,
}

impl CredentialMasks {
    fn new(mut paths: HostCredentials, home: &Path, tmp: &Path) -> Result<Self> {
        let default_config = home.join(".config");
        let xdg_config = from_environment("XDG_CONFIG_HOME", default_config.clone());
        paths.stores.extend([
            home.join(".ssh"),
            home.join(".git-credentials"),
            crate::resend_key::path_in(home),
            from_environment("GH_CONFIG_DIR", xdg_config.join("gh")),
        ]);
        for config in [default_config, xdg_config] {
            paths.stores.extend([
                config.join("gh"),
                config.join("git/credentials"),
                config.join("thirdshift-app"),
            ]);
        }
        let blank = tmp.join("empty-credential");
        fs::write(&blank, "")?;
        Ok(Self { paths, blank })
    }

    /// Resolve paths for every launch, after the other mounts. A mint may
    /// create a file after the sandbox and its private home were prepared.
    pub(super) fn arguments(&self) -> Result<Vec<OsString>> {
        let files = self.paths.token_files.iter().filter(|path| path.is_file());
        let mut masked = std::collections::BTreeSet::new();
        for path in self.paths.stores.iter().chain(files) {
            match path.canonicalize() {
                Ok(path) => {
                    masked.insert(path);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("could not mask {}", path.display()));
                }
            }
        }
        let mut argv = Vec::new();
        for path in &masked {
            if path
                .ancestors()
                .skip(1)
                .any(|parent| masked.contains(parent))
            {
                continue;
            }
            if path.is_dir() {
                read_only_tmpfs(&mut argv, path);
            } else {
                argv.extend(["--ro-bind".into(), self.blank.as_path().into(), path.into()]);
            }
        }
        Ok(argv)
    }
}

/// Harnesses write sessions and refresh logins. Give them private copies of
/// their settings and credentials from the original home in Command scratch.
fn prepare_home(
    launch: &mut Launch,
    home: &Path,
    original: &Path,
    harness: Harness,
    read_machine: bool,
) -> Result<()> {
    fs::create_dir_all(home)?;
    fs::set_permissions(home, fs::Permissions::from_mode(0o700))?;
    let config = from_environment("XDG_CONFIG_HOME", original.join(".config"));
    let data = from_environment("XDG_DATA_HOME", original.join(".local/share"));
    let claude = from_environment("CLAUDE_CONFIG_DIR", original.join(".claude"));
    for (name, relative) in std::iter::once(("HOME", "")).chain(crate::harness::PRIVATE_HOME_XDG) {
        let path = home.join(relative);
        fs::create_dir_all(&path)?;
        launch.set_env(name, &path);
    }
    if read_machine {
        // Keep access to the installed Rust toolchain and keep new caches private.
        let rustup = from_environment("RUSTUP_HOME", original.join(".rustup"));
        if rustup.is_dir() {
            launch.set_env("RUSTUP_HOME", &rustup);
        }
        let cargo_bin = from_environment("CARGO_HOME", original.join(".cargo")).join("bin");
        if cargo_bin.is_dir() {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let paths = std::iter::once(cargo_bin.clone())
                .chain(std::env::split_paths(&path).filter(|path| path != &cargo_bin));
            launch.set_env(
                "PATH",
                std::env::join_paths(paths).context("could not preserve Rust toolchain PATH")?,
            );
        }
    }
    if matches!(harness, Harness::Claude | Harness::Grok | Harness::Muse) {
        copy_files(
            &claude,
            &home.join(".claude"),
            &["CLAUDE.md", "settings.json"],
        )?;
        if read_machine {
            for relative in ["rules", "hooks", "skills", "plugins"] {
                link_if_present(&claude.join(relative), &home.join(".claude").join(relative))?;
            }
        }
    }
    match harness {
        Harness::Claude => {
            copy_files(original, home, &[".claude.json"])?;
            copy_files(&claude, &home.join(".claude"), &[".credentials.json"])?;
            launch.set_env("CLAUDE_CONFIG_DIR", home.join(".claude"));
        }
        Harness::Codex => {
            let source = from_environment("CODEX_HOME", original.join(".codex"));
            let dest = home.join(".codex");
            copy_files(&source, &dest, &["auth.json", "config.toml", "AGENTS.md"])?;
            if read_machine {
                for relative in ["skills", "rules"] {
                    link_if_present(&source.join(relative), &dest.join(relative))?;
                }
            }
            launch.set_env("CODEX_HOME", &dest);
        }
        Harness::Agy => {
            copy_files(
                original,
                home,
                &[
                    ".gemini/GEMINI.md",
                    ".gemini/settings.json",
                    ".gemini/antigravity-cli/antigravity-oauth-token",
                ],
            )?;
        }
        Harness::Grok => {
            copy_files(original, home, &[".grok/auth.json", ".grok/settings.json"])?;
            if read_machine {
                for relative in ["rules", "hooks"] {
                    link_if_present(
                        &original.join(".grok").join(relative),
                        &home.join(".grok").join(relative),
                    )?;
                }
            }
        }
        Harness::Muse => copy_files(
            &config,
            &home.join(".config"),
            &[
                "muse/auth.json",
                "muse/auth.json.lock",
                "muse/settings.json",
            ],
        )?,
        Harness::OpenCode => {
            copy_files(
                &config,
                &home.join(".config"),
                &[
                    "opencode/opencode.json",
                    "opencode/opencode.jsonc",
                    "opencode/AGENTS.md",
                ],
            )?;
            copy_files(&data, &home.join(".local/share"), &["opencode/auth.json"])?;
        }
        Harness::Kimi => {
            use crate::harness::kimi::{HOME_ENV, HOME_FILES, HOME_NAME};
            let source = from_environment(HOME_ENV, original.join(HOME_NAME));
            let dest = home.join(HOME_NAME);
            copy_files(&source, &dest, &HOME_FILES)?;
            launch.set_env(HOME_ENV, &dest);
        }
    }
    Ok(())
}

/// Refuse Unix-domain sockets. The read-only bind does not stop `connect` to
/// a host service (a session bus, systemd, or a container engine) that then
/// writes outside the worktree and scratch. TCP and connected stream socketpairs stay
/// available for runtimes. Datagram pairs are refused because their endpoints
/// can reconnect to host sockets. `io_uring_setup` is refused as well: a ring
/// can issue the blocked calls from a worker this filter does not see.
fn host_socket_filter() -> Result<Vec<u8>> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        Ok(unix_socket_program())
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        anyhow::bail!(
            "Triage sandbox failed to start: Unix-socket confinement is not built for this architecture"
        )
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn unix_socket_program() -> Vec<u8> {
    // linux/audit.h: EM_* with the 64-bit and little-endian flags. These are
    // the seccomp ABI values, not something libc exports.
    #[cfg(target_arch = "x86_64")]
    let arch: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    let arch: u32 = 0xC000_00B7;
    let deny_arch = libc::SECCOMP_RET_ERRNO | (libc::EPERM as u32);
    let deny_unix = libc::SECCOMP_RET_ERRNO | (libc::EAFNOSUPPORT as u32);
    // Jump offsets skip that many following instructions. Zero falls through.
    // A wrong architecture returns EPERM for every syscall, and so does a
    // number with the x32 bit set: x32 shares x86_64's arch value but numbers
    // its calls differently, so its socket(2) would miss the exact matches
    // below. No aarch64 syscall number reaches that bit. io_uring_setup,
    // AF_UNIX sockets and datagram socketpairs return EAFNOSUPPORT.
    // Mask creation flags before comparing a socketpair's type.
    [
        sock_filter(LD_W_ABS, 0, 0, 4),
        sock_filter(JMP_JEQ_K, 1, 0, arch),
        sock_filter(RET_K, 0, 0, deny_arch),
        sock_filter(LD_W_ABS, 0, 0, 0),
        sock_filter(JMP_JGE_K, 0, 1, X32_SYSCALL_BIT),
        sock_filter(RET_K, 0, 0, deny_arch),
        sock_filter(JMP_JEQ_K, 9, 0, libc::SYS_io_uring_setup as u32),
        sock_filter(JMP_JEQ_K, 5, 0, libc::SYS_socket as u32),
        sock_filter(JMP_JEQ_K, 1, 0, libc::SYS_socketpair as u32),
        sock_filter(RET_K, 0, 0, libc::SECCOMP_RET_ALLOW),
        sock_filter(LD_W_ABS, 0, 0, 24),
        sock_filter(
            (libc::BPF_ALU | libc::BPF_AND | libc::BPF_K) as u16,
            0,
            0,
            !(libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) as u32,
        ),
        sock_filter(JMP_JEQ_K, 3, 2, libc::SOCK_DGRAM as u32),
        sock_filter(LD_W_ABS, 0, 0, 16),
        sock_filter(JMP_JEQ_K, 1, 0, libc::AF_UNIX as u32),
        sock_filter(RET_K, 0, 0, libc::SECCOMP_RET_ALLOW),
        sock_filter(RET_K, 0, 0, deny_unix),
    ]
    .concat()
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const LD_W_ABS: u16 = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const JMP_JEQ_K: u16 = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const JMP_JGE_K: u16 = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
/// x86_64's `__X32_SYSCALL_BIT`; libc exports it only to x32 builds.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const X32_SYSCALL_BIT: u32 = 0x4000_0000;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const RET_K: u16 = (libc::BPF_RET | libc::BPF_K) as u16;

/// One classic BPF `sock_filter`, native endian: code, jt, jf, k.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn sock_filter(code: u16, jt: u8, jf: u8, k: u32) -> [u8; 8] {
    let mut bytes = [0; 8];
    bytes[..2].copy_from_slice(&code.to_ne_bytes());
    bytes[2] = jt;
    bytes[3] = jf;
    bytes[4..].copy_from_slice(&k.to_ne_bytes());
    bytes
}

fn from_environment(name: &str, default: PathBuf) -> PathBuf {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map_or(default, PathBuf::from)
}

fn copy_files(source: &Path, dest: &Path, paths: &[&str]) -> Result<()> {
    fs::create_dir_all(dest)?;
    for relative in paths {
        let source = source.join(relative);
        if source.exists() {
            let dest = dest.join(relative);
            fs::create_dir_all(dest.parent().expect("copied file has a parent"))?;
            fs::copy(&source, &dest)
                .with_context(|| format!("could not copy {}", source.display()))?;
        }
    }
    Ok(())
}

fn link_if_present(source: &Path, dest: &Path) -> Result<()> {
    if source.exists() {
        fs::create_dir_all(dest.parent().expect("linked file has a parent"))?;
        symlink(source, dest)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Run `test` again in a child test process with `variable` set. The
    /// child installs the production filter itself, so these checks need
    /// neither bwrap nor unprivileged namespaces.
    fn in_filtered_child(
        test: &str,
        variable: &str,
        value: &std::ffi::OsStr,
    ) -> std::process::Output {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(variable, value)
            .output()
            .unwrap()
    }

    /// Install the exact production filter on this test process.
    fn install_host_socket_filter() {
        let filter = super::host_socket_filter().unwrap();
        let program = libc::sock_fprog {
            len: (filter.len() / std::mem::size_of::<libc::sock_filter>()) as u16,
            filter: filter.as_ptr().cast_mut().cast(),
        };
        assert_eq!(
            unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) },
            0
        );
        assert_eq!(
            unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program) },
            0,
            "{}",
            std::io::Error::last_os_error()
        );
    }

    /// bwrap, when it can start here: without user namespaces it cannot, and
    /// the launch test reports itself skipped.
    fn starting_bwrap(reason: &str) -> Option<std::path::PathBuf> {
        let bwrap = crate::sandbox::find_bwrap().filter(|bwrap| {
            std::process::Command::new(bwrap)
                .args(["--ro-bind", "/", "/", "--", "/bin/true"])
                .output()
                .is_ok_and(|output| output.status.success())
        });
        if bwrap.is_none() {
            println!("SKIPPED ({reason}): bwrap cannot start");
        }
        bwrap
    }

    #[test]
    fn read_machine_starts_when_bwrap_does_not_support_disable_userns() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let bwrap = temp.path().join("bwrap");
        // Model older Bubblewrap's option parser without needing host namespaces.
        std::fs::write(
            &bwrap,
            r#"#!/bin/sh
for arg do
    if [ "$arg" = --disable-userns ]; then
        echo 'bwrap: Unknown option --disable-userns' >&2
        exit 1
    fi
done
exit 0
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
        let worktree = temp.path().join("worktree");
        let user_home = temp.path().join("home");
        std::fs::create_dir(&worktree).unwrap();
        std::fs::create_dir(&user_home).unwrap();

        super::prepare_around(
            &worktree,
            crate::harness::Harness::Agy,
            &bwrap,
            "/bin/sh".into(),
            &user_home,
            Some(super::HostCredentials::default()),
        )
        .unwrap();
    }

    #[test]
    fn read_machine_keeps_home_installed_rust_tools_available() {
        use std::os::unix::fs::PermissionsExt;

        const FIXTURE: &str = "THIRDSHIFT_TRIAGE_RUSTUP_FIXTURE";
        if std::env::var_os(FIXTURE).is_none() {
            let Some(rustup) = crate::process::find_executable("rustup") else {
                println!("SKIPPED (Triage Rust toolchain): rustup is not on PATH");
                return;
            };
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(FIXTURE, rustup)
                .env_remove("RUSTUP_HOME")
                .env_remove("CARGO_HOME")
                .env_remove("RUSTUP_TOOLCHAIN")
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let Some(bwrap) = starting_bwrap("Triage Rust toolchain") else {
            return;
        };
        let temp = tempfile::tempdir().unwrap();
        let worktree = temp.path().join("worktree");
        let user_home = temp.path().join("host home");
        let cargo_bin = user_home.join(".cargo/bin");
        let rustup_home = user_home.join(".rustup");
        let toolchain = rustup_home.join("toolchains/thirdshift-fixture/bin");
        std::fs::create_dir(&worktree).unwrap();
        std::fs::create_dir_all(&cargo_bin).unwrap();
        std::fs::create_dir_all(&toolchain).unwrap();
        std::fs::copy(std::env::var_os(FIXTURE).unwrap(), cargo_bin.join("rustup")).unwrap();
        for tool in ["cargo", "rustc"] {
            std::fs::hard_link(cargo_bin.join("rustup"), cargo_bin.join(tool)).unwrap();
            let binary = toolchain.join(tool);
            std::fs::write(
                &binary,
                format!("#!/bin/sh\necho '{tool} 1.99.0 (fixture)'\n"),
            )
            .unwrap();
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let settings = "version = '12'\ndefault_toolchain = 'thirdshift-fixture'\n";
        std::fs::write(rustup_home.join("settings.toml"), settings).unwrap();
        let launch = super::prepare_around(
            &worktree,
            crate::harness::Harness::Agy,
            &bwrap,
            "/bin/sh".into(),
            &user_home,
            Some(super::HostCredentials::default()),
        )
        .unwrap();
        let script = r#"set -e
cargo --version
rustc --version
if (echo changed > "$RUSTUP_HOME/settings.toml") 2>/dev/null; then exit 31; fi
if (echo changed > "$RUSTUP_HOME/../.cargo/blocked") 2>/dev/null; then exit 32; fi
mkdir -p "$HOME/.cargo/registry"
echo cached > "$HOME/.cargo/registry/cache"
"#;
        let output = launch
            .command(&["-c".into(), script.into()])
            .unwrap()
            .current_dir(&worktree)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "cargo 1.99.0 (fixture)\nrustc 1.99.0 (fixture)\n"
        );
        assert_eq!(
            std::fs::read_to_string(rustup_home.join("settings.toml")).unwrap(),
            settings
        );
        assert!(!cargo_bin.join("blocked").exists());
        assert!(!user_home.join(".cargo/registry").exists());
        assert_eq!(
            std::fs::read_to_string(worktree.join(".thirdshift-tmp/home/.cargo/registry/cache"))
                .unwrap(),
            "cached\n"
        );
    }

    #[test]
    fn the_read_machine_launch_reads_the_host_and_writes_only_its_worktree() {
        let Some(bwrap) = starting_bwrap("Triage read-machine launch") else {
            return;
        };
        let temp = tempfile::tempdir().unwrap();
        let worktree = temp.path().join("worktree");
        let user_home = temp.path().join("home");
        let outside = temp.path().join("outside.txt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(user_home.join(".gemini")).unwrap();
        std::fs::write(user_home.join(".gemini/settings.json"), "original").unwrap();
        std::fs::write(&outside, "host file").unwrap();
        let launch = super::prepare_around(
            &worktree,
            crate::harness::Harness::Agy,
            &bwrap,
            "/bin/sh".into(),
            &user_home,
            Some(super::HostCredentials::default()),
        )
        .unwrap();
        let script = format!(
            "cat {outside:?} || exit 11\n\
             echo changed > {outside:?} 2>/dev/null && exit 12\n\
             echo inside > inside.txt || exit 13\n\
             echo refreshed > \"$HOME/.gemini/settings.json\" || exit 14\n\
             command -v python3 > /dev/null || exit 15\n\
             python3 -c 'import socket; socket.socket(socket.AF_UNIX)' 2> /dev/null && exit 16\n\
             exit 0\n"
        );
        let output = launch
            .command(&["-c".into(), script])
            .unwrap()
            .current_dir(&worktree)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "host file");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "host file");
        assert_eq!(
            std::fs::read_to_string(worktree.join("inside.txt")).unwrap(),
            "inside\n"
        );
        assert_eq!(
            std::fs::read_to_string(user_home.join(".gemini/settings.json")).unwrap(),
            "original"
        );
    }

    #[test]
    fn read_machine_blocks_socketpair_reconnection_to_host_service() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixDatagram;
        const HOST_SOCKET: &str = "THIRDSHIFT_TEST_FILTERED_SOCKETPAIR_HOST_PATH";
        if let Some(path) = std::env::var_os(HOST_SOCKET) {
            install_host_socket_filter();
            let (mut sender, mut receiver) = std::os::unix::net::UnixStream::pair().unwrap();
            sender.write_all(b"runtime").unwrap();
            let mut received = [0; 7];
            receiver.read_exact(&mut received).unwrap();
            assert_eq!(&received, b"runtime");
            if let Ok((endpoint, _peer)) = UnixDatagram::pair()
                && endpoint.connect(path).is_ok()
            {
                let _ = endpoint.send(b"delegate");
            }
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("host-service.sock");
        let marker = temp.path().join("host-wrote");
        let host = UnixDatagram::bind(&path).unwrap();
        host.set_nonblocking(true).unwrap();
        let output = in_filtered_child(
            "sandbox::triage::tests::read_machine_blocks_socketpair_reconnection_to_host_service",
            HOST_SOCKET,
            path.as_os_str(),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let mut message = [0u8; 32];
        if let Ok(length) = host.recv(&mut message) {
            assert_eq!(&message[..length], b"delegate");
            std::fs::write(&marker, "written by host service").unwrap();
        }
        assert!(
            !marker.exists(),
            "production seccomp allowed a host-service write through socketpair(AF_UNIX, SOCK_DGRAM)"
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn host_socket_filter_refuses_x32_socket_calls() {
        const CHILD: &str = "THIRDSHIFT_TEST_FILTERED_X32_CHILD";
        if std::env::var_os(CHILD).is_some() {
            install_host_socket_filter();
            // __X32_SYSCALL_BIT | SYS_socket is socket(2) on a kernel with the x32 ABI.
            let fd = unsafe {
                libc::syscall(
                    0x4000_0000 | libc::SYS_socket,
                    libc::AF_UNIX,
                    libc::SOCK_STREAM,
                    0,
                )
            };
            let errno = std::io::Error::last_os_error().raw_os_error();
            // ENOSYS, or a descriptor, means the filter let the call through.
            assert!(
                fd < 0 && errno != Some(libc::ENOSYS),
                "x32 socket(AF_UNIX) passed the filter: fd {fd}, errno {errno:?}"
            );
            return;
        }
        let output = in_filtered_child(
            "sandbox::triage::tests::host_socket_filter_refuses_x32_socket_calls",
            CHILD,
            std::ffi::OsStr::new("1"),
        );
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
