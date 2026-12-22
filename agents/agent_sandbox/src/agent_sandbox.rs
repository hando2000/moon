//! Runs one command confined by the operating system: Seatbelt on macOS, bubblewrap on Linux.
//! Nothing here falls back to running a command unconfined.

pub mod protected_paths;

mod denials;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod supervise;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(any(target_os = "macos", test))]
mod seatbelt;

use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use agent_spi::{CancellationToken, SandboxCapabilities, SandboxCommand, SandboxOutput};
use anyhow::{Context as _, Result, ensure};

/// What a confined command can reach. Everything on disk stays readable except `unreadable`,
/// because toolchains live in too many places to list. When paths nest, the innermost one wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxPolicy {
    /// A missing directory is created only when it sits next to a `Cargo.toml`, otherwise ignored.
    pub writable: Vec<PathBuf>,
    /// Paths that stay read-only when `writable` contains them. Linux cannot protect a path that
    /// does not exist, so there a missing one makes the command fail instead of running.
    pub read_only_within_writable: Vec<PathBuf>,
    pub unreadable: Vec<PathBuf>,
    /// Paths to keep readable even when they are inside an unreadable or temporary directory, such
    /// as a worktree that Moon keeps in its data directory.
    pub readable: Vec<PathBuf>,
    pub network: bool,
}

impl SandboxPolicy {
    /// The policy for a command that runs without asking.
    ///
    /// Only `target/` is writable, not the whole project. Edits have their own tool, which asks
    /// for protected paths and records a baseline for rewind; a command that could write source
    /// files would bypass both. It also means a protected path that does not exist yet, such as
    /// `.cargo/config.toml`, cannot be created. The cost is that Cargo fails when `Cargo.lock` is
    /// missing or out of date. Widening `writable` gives up all of that, so do it
    /// only for a command the person has approved.
    pub fn for_project(root: &Path) -> Result<Self> {
        let home = dirs::home_dir().context("Cannot find the home directory")?;
        Self::for_project_with_home(root, &home)
    }

    pub fn for_project_with_home(root: &Path, home: &Path) -> Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("Cannot open {}", root.display()))?;
        let target = root.join("target");
        if std::fs::symlink_metadata(&target).is_ok() {
            // Following the link would hand the command write access somewhere else.
            ensure!(
                target.canonicalize()?.starts_with(&root),
                "{} links outside the project",
                target.display()
            );
        }
        let toolchain_directory = |variable: &str, default: &str| {
            std::env::var_os(variable)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(default))
        };
        let cargo_home = toolchain_directory("CARGO_HOME", ".cargo");
        let mut unreadable = [
            ".ssh",
            ".aws",
            ".azure",
            ".gnupg",
            ".kube",
            ".docker",
            ".netrc",
            ".npmrc",
            ".pypirc",
            ".git-credentials",
            ".vault-token",
            ".password-store",
            ".claude",
            ".claude.json",
            ".codex",
            ".config/gh",
            ".config/hub",
            ".config/op",
            ".config/gcloud",
            ".config/git/credentials",
            ".local/share/keyrings",
            "Library/Keychains",
            "Library/Cookies",
        ]
        .map(|path| home.join(path))
        .to_vec();
        for directory in [home.join(".cargo"), cargo_home.clone()] {
            unreadable.push(directory.join("credentials"));
            unreadable.push(directory.join("credentials.toml"));
        }
        unreadable.push(paths::data_dir().clone());
        unreadable.push(paths::config_dir().clone());
        Ok(Self {
            writable: vec![target],
            read_only_within_writable: protected_paths::protected_entries(&root),
            unreadable,
            readable: vec![
                root,
                cargo_home,
                toolchain_directory("RUSTUP_HOME", ".rustup"),
            ],
            network: false,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SandboxLimits {
    pub timeout: Duration,
    /// For each of stdout and stderr. Longer output keeps its first and last halves.
    pub output_bytes: usize,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10 * 60),
            output_bytes: 256 * 1024,
        }
    }
}

/// What this machine can confine, found by running commands that try to get out. The first call
/// blocks while they run, so make it off the main thread; later calls return the cached answer.
pub fn capabilities() -> SandboxCapabilities {
    static CAPABILITIES: OnceLock<SandboxCapabilities> = OnceLock::new();
    *CAPABILITIES.get_or_init(probe)
}

/// Runs `command` confined by `policy` and returns when it and everything it started are gone.
///
/// Dropping the future stops the command, as does `cancellation`, which returns an error. Running
/// out of time returns what was printed so far, with no exit code and a note at the end of stderr.
pub async fn run(
    command: SandboxCommand,
    policy: &SandboxPolicy,
    cancellation: &CancellationToken,
    limits: SandboxLimits,
) -> Result<SandboxOutput> {
    ensure!(!cancellation.is_cancelled(), "The command was cancelled");
    let policy = policy.clone();
    let stop = cancellation.child_token();
    let _stop_when_dropped = stop.clone().drop_guard();
    let (sender, receiver) = futures::channel::oneshot::channel();
    // Linux kills the command when the thread that started it ends, so it needs a thread that
    // lives exactly as long as it does. A pool's thread can retire earlier.
    std::thread::Builder::new()
        .name("agent-sandbox".into())
        .spawn(move || {
            let result = if capabilities() == SandboxCapabilities::Unavailable {
                Err(anyhow::anyhow!("This computer cannot sandbox commands"))
            } else {
                run_blocking(&command, &policy, &stop, limits)
            };
            if sender.send(result).is_err() {
                log::debug!("A sandboxed command was dropped before it finished");
            }
        })?;
    receiver.await.context("The sandbox stopped unexpectedly")?
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn run_blocking(
    _: &SandboxCommand,
    _: &SandboxPolicy,
    _: &CancellationToken,
    _: SandboxLimits,
) -> Result<SandboxOutput> {
    anyhow::bail!("This computer cannot sandbox commands")
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn probe() -> SandboxCapabilities {
    SandboxCapabilities::Unavailable
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_blocking(
    command: &SandboxCommand,
    policy: &SandboxPolicy,
    stop: &CancellationToken,
    limits: SandboxLimits,
) -> Result<SandboxOutput> {
    let staging = Staging::new()?;
    let rules = resolve(policy)?;
    let working_directory = command
        .working_directory
        .canonicalize()
        .with_context(|| format!("Cannot open {}", command.working_directory.display()))?;
    let mut process = platform::command(command, &working_directory, &rules, policy, &staging)?;
    process.env_clear().envs(environment(
        policy,
        &rules,
        &platform::temporary_directory(&staging),
    ));
    let output = supervise::supervise(process, &staging, stop, limits)?;
    if output.exit_code != Some(0) {
        for denial in denials::find(&output.stderr) {
            log::info!(
                "Sandbox denied {} on {} ({})",
                denial.operation,
                denial.path.as_deref().unwrap_or("an unnamed path"),
                command.program
            );
        }
    }
    Ok(output)
}

/// Host files that one command needs: its temporary directory and what stands in for hidden files.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Staging {
    root: PathBuf,
    directory: Option<tempfile::TempDir>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Staging {
    fn new() -> Result<Self> {
        let directory = tempfile::Builder::new().prefix("moon-sandbox-").tempdir()?;
        let root = directory.path().canonicalize()?;
        std::fs::create_dir(root.join("tmp"))?;
        for name in ["empty", "denied"] {
            std::fs::write(root.join(name), "")?;
        }
        Ok(Self {
            root,
            directory: Some(directory),
        })
    }

    fn temporary(&self) -> PathBuf {
        self.root.join("tmp")
    }

    fn empty_file(&self) -> PathBuf {
        self.root.join("empty")
    }

    #[cfg(target_os = "macos")]
    fn denied_marker(&self) -> PathBuf {
        self.root.join("denied")
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(directory) = self.directory.take()
            && let Err(error) = directory.close()
        {
            log::warn!("Could not remove a sandbox's temporary directory: {error}");
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Access {
    Read,
    Write,
    ReadOnly,
    Hidden,
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    path: PathBuf,
    access: Access,
}

/// Turns a policy into rules on real paths, outermost first. Both platforms apply the last rule
/// that covers a path, and both check the real path rather than the symlink that led there.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn resolve(policy: &SandboxPolicy) -> Result<Vec<Rule>> {
    let mut rules = Vec::new();
    for path in &policy.unreadable {
        let path = resolve_path(path);
        // Dotfile managers keep the real `~/.aws/credentials` elsewhere and link to it.
        if let Ok(entries) = std::fs::read_dir(&path) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_symlink())
                    && let Ok(path) = entry.path().canonicalize()
                {
                    rules.push(Rule {
                        path,
                        access: Access::Hidden,
                    });
                }
            }
        }
        rules.push(Rule {
            path,
            access: Access::Hidden,
        });
    }
    for path in &policy.readable {
        rules.push(Rule {
            path: resolve_path(path),
            access: Access::Read,
        });
    }
    let mut writable = Vec::new();
    for path in &policy.writable {
        if std::fs::symlink_metadata(path).is_err()
            && path
                .parent()
                .is_some_and(|parent| parent.join("Cargo.toml").is_file())
        {
            std::fs::create_dir(path)
                .with_context(|| format!("Cannot create {}", path.display()))?;
        }
        if let Ok(path) = path.canonicalize() {
            writable.push(path.clone());
            rules.push(Rule {
                path,
                access: Access::Write,
            });
        }
    }
    for path in &policy.read_only_within_writable {
        let path = resolve_path(path);
        if writable.iter().any(|writable| path.starts_with(writable)) {
            rules.push(Rule {
                path,
                access: Access::ReadOnly,
            });
        }
    }
    sort_rules(&mut rules);
    Ok(rules)
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn sort_rules(rules: &mut Vec<Rule>) {
    rules.sort_by(|left, right| {
        (left.path.components().count(), left.access, &left.path).cmp(&(
            right.path.components().count(),
            right.access,
            &right.path,
        ))
    });
    rules.dedup();
}

/// The real path, or for a path that does not exist, its name under its real parent.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn resolve_path(path: &Path) -> PathBuf {
    path.canonicalize()
        .ok()
        .or_else(|| {
            path.parent()?
                .canonicalize()
                .ok()?
                .join(path.file_name()?)
                .into()
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// Variables a build needs. Everything else stays behind, because any variable may hold a token.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ENVIRONMENT: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LANGUAGE",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    "TZ",
    "CARGO_HOME",
    "CARGO_INCREMENTAL",
    "CARGO_BUILD_JOBS",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "RUST_BACKTRACE",
    "CC",
    "CXX",
    "AR",
    "CFLAGS",
    "CXXFLAGS",
    "SDKROOT",
    "DEVELOPER_DIR",
    "MACOSX_DEPLOYMENT_TARGET",
    "LD_LIBRARY_PATH",
    "LIBCLANG_PATH",
    "PKG_CONFIG_PATH",
];

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn environment(
    policy: &SandboxPolicy,
    rules: &[Rule],
    temporary: &Path,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut environment: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
        .filter(|(name, _)| {
            name.to_str()
                .is_some_and(|name| ENVIRONMENT.contains(&name) || name.starts_with("LC_"))
        })
        .collect();
    for name in ["TMPDIR", "TMP", "TEMP"] {
        environment.push((name.into(), temporary.into()));
    }
    // `git status` otherwise tries to rewrite the index.
    environment.push(("GIT_OPTIONAL_LOCKS".into(), "0".into()));
    environment.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
    if !policy.network {
        environment.push(("CARGO_NET_OFFLINE".into(), "true".into()));
    }
    // Configuration or a nested workspace could otherwise put the target directory somewhere
    // read-only.
    if let Some(target) = rules.iter().find(|rule| {
        rule.access == Access::Write && rule.path.file_name().is_some_and(|name| name == "target")
    }) {
        environment.push(("CARGO_TARGET_DIR".into(), target.path.clone().into()));
    }
    environment
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn probe() -> SandboxCapabilities {
    for (network, capabilities) in [
        (false, SandboxCapabilities::FilesystemAndNetwork),
        (true, SandboxCapabilities::Filesystem),
    ] {
        match probe_confinement(network) {
            Ok(()) => return capabilities,
            Err(error) => {
                log::warn!("Sandbox check failed (network allowed: {network}): {error:#}")
            }
        }
    }
    SandboxCapabilities::Unavailable
}

/// Exit codes tell the log which part failed: 3 read a hidden file, 4 wrote outside, 5 could not
/// write its temporary directory, 6 reached the network.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn probe_confinement(network: bool) -> Result<()> {
    // Not in the system's temporary directory: Linux replaces that whole directory, which would
    // hide a failure to enforce the rules themselves.
    let base = dirs::cache_dir().context("No cache directory")?;
    std::fs::create_dir_all(&base)?;
    let directory = tempfile::Builder::new()
        .prefix("moon-sandbox-probe-")
        .tempdir_in(base)?;
    let secret = directory.path().join("secret");
    std::fs::write(&secret, "secret")?;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let script = r#"
        test "$(cat "$1/secret" 2>/dev/null)" = secret && exit 3
        (echo x > "$1/outside") 2>/dev/null && exit 4
        echo x > "$TMPDIR/inside" || exit 5
        test "$3" = true && exit 0
        (exec 3<>"/dev/tcp/127.0.0.1/$2") 2>/dev/null && exit 6
        exit 0
    "#;
    let command = SandboxCommand {
        program: "bash".into(),
        arguments: vec![
            "-c".into(),
            script.into(),
            "probe".into(),
            directory.path().to_string_lossy().into_owned(),
            listener.local_addr()?.port().to_string(),
            network.to_string(),
        ],
        working_directory: directory.path().to_path_buf(),
    };
    let policy = SandboxPolicy {
        unreadable: vec![secret],
        network,
        ..SandboxPolicy::default()
    };
    let limits = SandboxLimits {
        timeout: Duration::from_secs(10),
        output_bytes: 4096,
    };
    let output = run_blocking(&command, &policy, &CancellationToken::new(), limits)?;
    ensure!(
        output.exit_code == Some(0),
        "exit code {:?}: {}",
        output.exit_code,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    ensure!(
        !directory.path().join("outside").exists(),
        "a write escaped"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_policy_writes_only_to_target() {
        let project = tempfile::tempdir().expect("project");
        let root = project.path().canonicalize().expect("root");
        let policy =
            SandboxPolicy::for_project_with_home(&root, Path::new("/home/person")).expect("policy");
        assert_eq!(policy.writable, [root.join("target")]);
        assert!(!policy.network);
        for path in [".git", ".cargo", ".moon", "build.rs", "Cargo.toml"] {
            let path = root.join(path);
            assert!(policy.read_only_within_writable.contains(&path), "{path:?}");
            assert!(protected_paths::classify_path(&root, &path).is_some());
        }
        for path in [
            ".ssh",
            ".aws",
            ".gnupg",
            ".config/gh",
            ".netrc",
            ".docker",
            ".kube",
        ] {
            assert!(
                policy
                    .unreadable
                    .contains(&Path::new("/home/person").join(path)),
                "{path}"
            );
        }
        assert!(policy.unreadable.contains(paths::data_dir()));
    }

    #[cfg(unix)]
    #[test]
    fn a_target_that_links_out_of_the_project_is_refused() {
        let project = tempfile::tempdir().expect("project");
        let outside = tempfile::tempdir().expect("outside");
        std::os::unix::fs::symlink(outside.path(), project.path().join("target")).expect("link");
        assert!(SandboxPolicy::for_project(project.path()).is_err());
    }
}
