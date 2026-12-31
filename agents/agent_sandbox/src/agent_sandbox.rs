//! Runs one command confined by the operating system: Seatbelt on macOS, bubblewrap on Linux.
//! Nothing here falls back to running a command unconfined.

pub mod protected_paths;

mod agent_target;
mod build_code;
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
    collections::HashMap,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

pub use agent_target::{AgentTargets, mentions_agent_target};

use agent_spi::{CancellationToken, SandboxCapabilities, SandboxCommand, SandboxOutput};
use anyhow::{Context as _, Result, ensure};

/// What a confined command can reach. Everything on disk stays readable except `unreadable`,
/// because toolchains live in too many places to list. When paths nest, the innermost one wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxPolicy {
    /// Real paths of directories that exist. Following a link here would hand the command write
    /// access somewhere else, so a path that turns out to be one makes the command fail.
    pub writable: Vec<PathBuf>,
    /// Paths that stay read-only when `writable` contains them. Linux cannot protect a path that
    /// does not exist, so there a missing one makes the command fail instead of running.
    pub read_only_within_writable: Vec<PathBuf>,
    pub unreadable: Vec<PathBuf>,
    /// Paths to keep readable even when they are inside an unreadable or temporary directory, such
    /// as a worktree that Moon keeps in its data directory.
    pub readable: Vec<PathBuf>,
    /// Where Cargo puts its output, whatever its configuration says.
    pub cargo_target: Option<PathBuf>,
    pub network: Network,
}

/// Where a confined command's connections can go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Network {
    #[default]
    Off,
    /// This computer only. Linux gives each command a loopback of its own, which is also there
    /// when the network is off. macOS shares the computer's and counts all of the computer's
    /// addresses as `localhost`, so a command can reach other services that listen here.
    Loopback,
    /// `Loopback`, plus the system services that a headless Chromium needs on macOS. In return the
    /// person's temporary and cache directories, where other programs keep their sockets, are hidden
    /// there. With a `port` macOS opens no other; Linux needs no such limit.
    LoopbackAndBrowser {
        port: Option<u16>,
    },
    Internet,
}

/// What a policy takes from the computer rather than from the project.
#[derive(Clone, Debug)]
pub struct Surroundings {
    pub home: PathBuf,
    pub targets: AgentTargets,
    pub variables: HashMap<OsString, OsString>,
}

impl Surroundings {
    pub fn current() -> Result<Self> {
        Ok(Self {
            home: dirs::home_dir().context("Cannot find the home directory")?,
            targets: AgentTargets::default(),
            variables: std::env::vars_os().collect(),
        })
    }

    /// The absolute paths in a variable, which some tools let hold several.
    fn paths(&self, variable: &str) -> Vec<PathBuf> {
        self.variables
            .get(OsStr::new(variable))
            .map(|value| {
                std::env::split_paths(value)
                    // `HISTFILE=/dev/null` is common, and commands need the device.
                    .filter(|path| path.is_absolute() && !path.starts_with("/dev"))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn directory(&self, variable: &str, default: &str) -> PathBuf {
        self.paths(variable)
            .into_iter()
            .next()
            .unwrap_or_else(|| self.home.join(default))
    }

    /// Credentials, histories and Moon's own data, which a confined command must not read.
    pub fn unreadable(&self) -> Vec<PathBuf> {
        let mut unreadable = Vec::new();
        for path in PRIVATE_PATHS {
            unreadable.push(self.home.join(path));
            for (directory, variable) in [
                (".config/", "XDG_CONFIG_HOME"),
                (".local/share/", "XDG_DATA_HOME"),
            ] {
                if let Some(path) = path.strip_prefix(directory) {
                    unreadable.extend(
                        self.paths(variable)
                            .into_iter()
                            .map(|directory| directory.join(path)),
                    );
                }
            }
        }
        for variable in PRIVATE_VARIABLES {
            unreadable.extend(self.paths(variable));
        }
        for directory in [
            self.home.join(".cargo"),
            self.directory("CARGO_HOME", ".cargo"),
        ] {
            unreadable.push(directory.join("credentials"));
            unreadable.push(directory.join("credentials.toml"));
        }
        unreadable.push(paths::data_dir().clone());
        unreadable.push(paths::config_dir().clone());
        unreadable
    }
}

/// Credentials, browser profiles and histories, under the home directory.
const PRIVATE_PATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".azure",
    ".gnupg",
    ".kube",
    ".docker",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".pgpass",
    ".git-credentials",
    ".vault-token",
    ".password-store",
    ".terraform.d",
    ".terraformrc",
    ".m2/settings.xml",
    ".m2/settings-security.xml",
    ".gradle/gradle.properties",
    ".claude",
    ".claude.json",
    ".codex",
    ".gemini",
    ".config/gh",
    ".config/hub",
    ".config/op",
    ".config/gcloud",
    ".config/git/credentials",
    ".config/rclone",
    ".config/containers/auth.json",
    ".local/share/keyrings",
    ".local/share/opencode/auth.json",
    "Library/Keychains",
    "Library/Cookies",
    // Browser profiles.
    ".mozilla",
    ".config/mozilla",
    ".config/google-chrome",
    ".config/google-chrome-beta",
    ".config/chromium",
    ".config/BraveSoftware",
    ".config/microsoft-edge",
    ".config/vivaldi",
    ".config/opera",
    ".librewolf",
    ".zen",
    "snap/firefox",
    "snap/chromium",
    ".var/app/org.mozilla.firefox",
    ".var/app/com.google.Chrome",
    ".var/app/org.chromium.Chromium",
    ".var/app/com.brave.Browser",
    ".var/app/com.microsoft.Edge",
    "Library/Safari",
    "Library/Containers/com.apple.Safari",
    "Library/Application Support/Firefox",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Google/Chrome Beta",
    "Library/Application Support/Chromium",
    "Library/Application Support/BraveSoftware",
    "Library/Application Support/Microsoft Edge",
    "Library/Application Support/Vivaldi",
    "Library/Application Support/com.operasoftware.Opera",
    "Library/Application Support/Arc",
    "Library/Application Support/zen",
    // Histories, which hold whatever was typed or pasted.
    ".bash_history",
    ".bash_sessions",
    ".zsh_history",
    ".zsh_sessions",
    ".zhistory",
    ".histfile",
    ".sh_history",
    ".local/share/fish",
    ".python_history",
    ".node_repl_history",
    ".psql_history",
    ".mysql_history",
    ".sqlite_history",
    ".rediscli_history",
    ".lesshst",
    ".viminfo",
];

/// Variables that move one of `PRIVATE_PATHS` somewhere else.
const PRIVATE_VARIABLES: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "GH_CONFIG_DIR",
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AZURE_CONFIG_DIR",
    "CLOUDSDK_CONFIG",
    "DOCKER_CONFIG",
    "GNUPGHOME",
    "HISTFILE",
    "KUBECONFIG",
    "NPM_CONFIG_USERCONFIG",
    "PGPASSFILE",
    "RCLONE_CONFIG",
    "REGISTRY_AUTH_FILE",
];

impl SandboxPolicy {
    /// The policy for a command that runs without asking.
    ///
    /// Only the project's directory in [`AgentTargets`] is writable, and nothing in the project.
    /// Edits have their own tool, which asks for protected paths and records a baseline for
    /// rewind; a command that could write source files would bypass both. The project's own
    /// `target/` holds programs that the person's next build runs without a sandbox. The cost is
    /// that Cargo fails when `Cargo.lock` is missing or out of date. Widening `writable` gives up
    /// all of that, so do it only for a command the person has approved.
    pub fn for_project(root: &Path) -> Result<Self> {
        Self::for_project_in(root, &Surroundings::current()?)
    }

    pub fn for_project_in(root: &Path, surroundings: &Surroundings) -> Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("Cannot open {}", root.display()))?;
        let target = surroundings.targets.open(&root)?;
        let mut unreadable = surroundings.unreadable();
        unreadable.retain(|path| *path != root);
        Ok(Self {
            writable: vec![target.clone()],
            read_only_within_writable: protected_paths::protected_entries(&root),
            unreadable,
            readable: vec![
                root,
                surroundings.directory("CARGO_HOME", ".cargo"),
                surroundings.directory("RUSTUP_HOME", ".rustup"),
            ],
            cargo_target: Some(target),
            network: Network::Off,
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

/// The processes that run under a Seatbelt profile which denies reading `denied` and allows
/// reading `allowed`. Both files must exist. A process cannot leave its sandbox, so this finds it
/// after it has lost its parent, group and environment.
#[cfg(target_os = "macos")]
pub fn processes_in_sandbox(denied: &Path, allowed: &Path) -> Result<Vec<libc::pid_t>> {
    platform::processes_in_marked_sandbox(denied, allowed)
}

/// Other programs can remove a socket between Moon listing it and the sandbox hiding it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const START_ATTEMPTS: usize = 5;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_blocking(
    command: &SandboxCommand,
    policy: &SandboxPolicy,
    stop: &CancellationToken,
    limits: SandboxLimits,
) -> Result<SandboxOutput> {
    let working_directory = command
        .working_directory
        .canonicalize()
        .with_context(|| format!("Cannot open {}", command.working_directory.display()))?;
    let mut attempt = 1;
    let output = loop {
        let staging = Staging::new()?;
        let mut rules = resolve(policy)?;
        let sockets = platform::hide_sockets(&mut rules)?;
        // What a command left running is found by what its profile lets it read, and the folder
        // that this file is in can be a hidden one.
        #[cfg(target_os = "macos")]
        rules.push(Rule {
            path: staging.empty_file(),
            access: Access::Read,
        });
        let mut process = platform::command(command, &working_directory, &rules, policy, &staging)?;
        process.env_clear().envs(environment(
            policy,
            &platform::temporary_directory(&staging),
        ));
        let output = supervise::supervise(process, &staging, stop, limits)?;
        if attempt == START_ATTEMPTS || !platform::lost_a_socket(&output, &sockets) {
            break output;
        }
        attempt += 1;
    };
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

/// The person's temporary and cache directories. Asked of the system, because `TMPDIR` can say
/// something else.
#[cfg(target_os = "macos")]
fn shared_directories() -> Result<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStringExt as _;

    [
        libc::_CS_DARWIN_USER_TEMP_DIR,
        libc::_CS_DARWIN_USER_CACHE_DIR,
    ]
    .into_iter()
    .map(|name| {
        let mut buffer = vec![0u8; 1024];
        // SAFETY: the buffer holds as many bytes as it says.
        let length = unsafe { libc::confstr(name, buffer.as_mut_ptr().cast(), buffer.len()) };
        ensure!(
            length > 1 && length <= buffer.len(),
            "macOS does not say where temporary files go"
        );
        buffer.truncate(length - 1);
        let path = PathBuf::from(OsString::from_vec(buffer));
        path.canonicalize()
            .with_context(|| format!("Cannot open {}", path.display()))
    })
    .collect()
}

/// Linux gives every sandbox temporary directories of its own.
#[cfg(target_os = "linux")]
fn shared_directories() -> Result<Vec<PathBuf>> {
    Ok(Vec::new())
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
    if matches!(policy.network, Network::LoopbackAndBrowser { .. }) {
        rules.extend(shared_directories()?.into_iter().map(|path| Rule {
            path,
            access: Access::Hidden,
        }));
    }
    for path in &policy.readable {
        rules.push(Rule {
            path: resolve_path(path),
            access: Access::Read,
        });
    }
    for path in &policy.writable {
        let resolved = path
            .canonicalize()
            .with_context(|| format!("Cannot open {}", path.display()))?;
        ensure!(
            resolved == *path && resolved.is_dir(),
            "{} must be a directory, not a link",
            path.display()
        );
        rules.push(Rule {
            path: resolved,
            access: Access::Write,
        });
    }
    for path in &policy.read_only_within_writable {
        let path = resolve_path(path);
        if policy
            .writable
            .iter()
            .any(|writable| path.starts_with(writable))
        {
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
fn environment(policy: &SandboxPolicy, temporary: &Path) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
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
    if policy.network != Network::Internet {
        environment.push(("CARGO_NET_OFFLINE".into(), "true".into()));
    }
    // Configuration or a nested workspace could otherwise put them somewhere read-only.
    if let Some(target) = &policy.cargo_target {
        environment.push(("CARGO_TARGET_DIR".into(), target.into()));
        environment.push(("CARGO_BUILD_BUILD_DIR".into(), target.into()));
    }
    environment
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn probe() -> SandboxCapabilities {
    for (network, capabilities) in [
        (Network::Off, SandboxCapabilities::FilesystemAndNetwork),
        (Network::Internet, SandboxCapabilities::Filesystem),
    ] {
        match probe_confinement(network) {
            Ok(()) => return capabilities,
            Err(error) => {
                log::warn!("Sandbox check failed (network: {network:?}): {error:#}")
            }
        }
    }
    SandboxCapabilities::Unavailable
}

/// Exit codes tell the log which part failed: 3 read a hidden file, 4 wrote outside, 5 could not
/// write its temporary directory, 6 reached the network.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn probe_confinement(network: Network) -> Result<()> {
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
            (network == Network::Internet).to_string(),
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
    fn a_project_policy_writes_only_to_the_agents_target() {
        let project = tempfile::tempdir().expect("project");
        let cache = tempfile::tempdir().expect("cache");
        let root = project.path().canonicalize().expect("root");
        let surroundings = Surroundings {
            home: "/home/person".into(),
            targets: AgentTargets::new(cache.path()),
            variables: [
                ("CODEX_HOME", "/elsewhere/codex"),
                ("XDG_CONFIG_HOME", "/elsewhere/config"),
                ("KUBECONFIG", "/elsewhere/a:/elsewhere/b"),
                ("HISTFILE", "/dev/null"),
                ("GH_CONFIG_DIR", "relative"),
            ]
            .map(|(name, value)| (name.into(), value.into()))
            .into(),
        };
        let policy = SandboxPolicy::for_project_in(&root, &surroundings).expect("policy");
        let [target] = policy.writable.as_slice() else {
            panic!("{:?}", policy.writable);
        };
        assert!(!target.starts_with(&root) && target.is_dir());
        assert!(target.starts_with(cache.path().canonicalize().expect("cache")));
        assert_eq!(policy.cargo_target.as_ref(), Some(target));
        assert!(!root.join("target").exists());
        assert_eq!(policy.network, Network::Off);
        for path in [".git", ".cargo", ".moon", "build.rs", "Cargo.toml"] {
            let path = root.join(path);
            assert!(policy.read_only_within_writable.contains(&path), "{path:?}");
            assert!(protected_paths::classify_path(&root, &path).is_some());
        }
        for path in [
            "/home/person/.ssh",
            "/home/person/.config/gh",
            "/home/person/.codex",
            "/home/person/.bash_history",
            "/elsewhere/codex",
            "/elsewhere/config/gh",
            "/elsewhere/a",
            "/elsewhere/b",
        ] {
            assert!(policy.unreadable.contains(&path.into()), "{path}");
        }
        assert!(policy.unreadable.contains(paths::data_dir()));
        for path in ["/dev/null", "relative"] {
            assert!(!policy.unreadable.contains(&path.into()), "{path}");
        }
    }

    /// An address of this computer that is not loopback. Connecting a UDP socket only picks the
    /// route, so nothing is sent.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn network_address() -> std::net::IpAddr {
        let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).expect("socket");
        socket.connect(("192.0.2.1", 9)).expect("a network route");
        let address = socket.local_addr().expect("address").ip();
        assert!(
            !address.is_loopback() && !address.is_unspecified(),
            "{address}"
        );
        address
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn connects(address: std::net::SocketAddr) -> bool {
        std::net::TcpStream::connect_timeout(&address, Duration::from_secs(3)).is_ok()
    }

    /// A public name server, which is certainly not this computer.
    #[cfg(target_os = "macos")]
    const ELSEWHERE: &str = "1.1.1.1";

    /// Whether the public name server answers a question for `github.com` over UDP.
    #[cfg(target_os = "macos")]
    fn name_server_answers() -> bool {
        let query = b"\x12\x34\x01\0\0\x01\0\0\0\0\0\0\x06github\x03com\0\0\x01\0\x01";
        let Ok(socket) = std::net::UdpSocket::bind(("0.0.0.0", 0)) else {
            return false;
        };
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        socket.send_to(query, (ELSEWHERE, 53)).is_ok() && socket.recv_from(&mut [0; 512]).is_ok()
    }

    /// Runs inside the sandbox: servers and clients on loopback, then attempts to get out.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[ignore = "a process that loopback_is_open_and_the_network_is_closed starts"]
    fn loopback_helper() {
        use std::io::{Read as _, Write as _};

        let Ok(outside) = std::env::var("OUTSIDE") else {
            return;
        };
        // Many development servers listen on every address and are visited on loopback.
        for host in ["127.0.0.1", "0.0.0.0"] {
            let listener = std::net::TcpListener::bind((host, 0)).expect("listen");
            let port = listener.local_addr().expect("address").port();
            let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
            let (mut server, _) = listener.accept().expect("accept");
            client.write_all(b"ping").expect("write");
            let mut received = [0; 4];
            server.read_exact(&mut received).expect("read");
            assert_eq!(&received, b"ping");
        }

        let outside: std::net::SocketAddr = outside.parse().expect("an address");
        assert!(!connects(outside), "reached {outside}");

        #[cfg(target_os = "macos")]
        {
            assert!(!name_server_answers(), "a datagram got out");
            // Measured, and written down here so that a change is noticed: the computer's own
            // address counts as `localhost`.
            let own = std::env::var("OWN").expect("this computer's address");
            assert!(connects(own.parse().expect("an address")), "{own}");
        }

        // Linux has a network of its own to listen in, so nobody outside reaches it. macOS has the
        // computer's, where the computer has to reach it, as the person does to see the app. One
        // computer cannot show what another one can reach.
        let listener = std::net::TcpListener::bind(("0.0.0.0", 0)).expect("listen");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("address").port();
        let written = std::env::var("PORT_FILE").expect("a file for the port");
        std::fs::write(written, port.to_string()).expect("write the port");
        // Nothing tells a listener that no one is coming, so it waits longer than the other side
        // takes to try.
        let started = std::time::Instant::now();
        let mut visited = false;
        while !visited && started.elapsed() < Duration::from_secs(4) {
            visited = listener.accept().is_ok();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(visited, cfg!(target_os = "macos"), "visit");
        println!("loopback only");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn loopback_is_open_and_the_network_is_closed() {
        if std::env::var("MOON_SANDBOX_TESTS").is_ok_and(|value| value == "skip") {
            return;
        }
        let directory = tempfile::tempdir().expect("directory");
        let root = directory.path().canonicalize().expect("root");
        let port_file = root.join("port");
        let address = network_address();
        let listener = std::net::TcpListener::bind(("0.0.0.0", 0)).expect("listen");
        let own = std::net::SocketAddr::new(address, listener.local_addr().expect("port").port());
        assert!(connects(own), "the control could not reach {own}");
        #[cfg(target_os = "linux")]
        let outside = own;
        #[cfg(target_os = "macos")]
        let outside = {
            let outside: std::net::SocketAddr =
                format!("{ELSEWHERE}:443").parse().expect("an address");
            assert!(connects(outside), "this test needs a network");
            assert!(name_server_answers(), "this test needs a network");
            outside
        };

        let program = std::env::current_exe().expect("the test program");
        let command = SandboxCommand {
            program: "env".into(),
            arguments: vec![
                format!("OUTSIDE={outside}"),
                format!("OWN={own}"),
                format!("PORT_FILE={}", port_file.display()),
                program.to_string_lossy().into_owned(),
                "--exact".into(),
                "tests::loopback_helper".into(),
                "--ignored".into(),
                "--nocapture".into(),
            ],
            working_directory: root.clone(),
        };
        let policy = SandboxPolicy {
            writable: vec![root],
            network: Network::Loopback,
            ..SandboxPolicy::default()
        };

        // Once the command has written its port to a file, someone tries to reach it: on Linux
        // from the network, on macOS from this computer.
        let local = std::net::Ipv4Addr::LOCALHOST.into();
        let visitor = if cfg!(target_os = "macos") {
            local
        } else {
            address
        };
        let visit = std::thread::spawn(move || {
            for _ in 0..500 {
                if let Some(port) = std::fs::read_to_string(&port_file)
                    .ok()
                    .and_then(|port| port.parse().ok())
                {
                    connects(std::net::SocketAddr::new(visitor, port));
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let output = futures::executor::block_on(run(
            command,
            &policy,
            &CancellationToken::new(),
            SandboxLimits::default(),
        ))
        .expect("command");
        visit.join().expect("visit");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.exit_code == Some(0) && stdout.contains("loopback only"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Without the resolver's socket every install would fail to find its registry.
    #[cfg(target_os = "macos")]
    #[test]
    fn loopback_and_internet_differ_in_resolving_names() {
        use std::net::ToSocketAddrs as _;

        if std::env::var("MOON_SANDBOX_TESTS").is_ok_and(|value| value == "skip") {
            return;
        }
        assert!(
            ("github.com", 443).to_socket_addrs().is_ok(),
            "this test needs a network"
        );
        let resolves = |network| {
            let output = futures::executor::block_on(run(
                SandboxCommand {
                    program: "/usr/bin/curl".into(),
                    arguments: [
                        "-sS",
                        "-o",
                        "/dev/null",
                        "--max-time",
                        "20",
                        "https://github.com",
                    ]
                    .map(String::from)
                    .to_vec(),
                    working_directory: "/".into(),
                },
                &SandboxPolicy {
                    network,
                    ..SandboxPolicy::default()
                },
                &CancellationToken::new(),
                SandboxLimits::default(),
            ))
            .expect("command");
            output.exit_code == Some(0)
        };
        assert!(!resolves(Network::Loopback));
        assert!(resolves(Network::Internet));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_browser_gets_one_port_and_no_shared_temporary_directory() {
        if std::env::var("MOON_SANDBOX_TESTS").is_ok_and(|value| value == "skip") {
            return;
        }
        let [temporary, _] = shared_directories()
            .expect("directories")
            .try_into()
            .expect("two of them");
        let shared = tempfile::tempdir_in(&temporary).expect("directory");
        let root = shared.path().canonicalize().expect("root");
        std::fs::write(root.join("other"), "of another program").expect("file");
        let own = root.join("own");
        std::fs::create_dir(&own).expect("directory");
        let listen = || std::net::TcpListener::bind(("127.0.0.1", 0)).expect("listen");
        let (allowed, other) = (listen(), listen());
        let port = |listener: &std::net::TcpListener| listener.local_addr().expect("port").port();
        let script = r#"
            cat ../other && exit 3
            echo x > ../new && exit 4
            test "$(realpath .)" = "$PWD" || exit 5
            echo x > written || exit 6
            (exec 3<>"/dev/tcp/127.0.0.1/$1") || exit 7
            (exec 3<>"/dev/tcp/127.0.0.1/$2") && exit 8
            exit 0
        "#;
        let run_with = |network| {
            futures::executor::block_on(run(
                SandboxCommand {
                    program: "/bin/bash".into(),
                    arguments: vec![
                        "-c".into(),
                        script.into(),
                        "bash".into(),
                        port(&allowed).to_string(),
                        port(&other).to_string(),
                    ],
                    working_directory: own.clone(),
                },
                &SandboxPolicy {
                    writable: vec![own.clone()],
                    network,
                    ..SandboxPolicy::default()
                },
                &CancellationToken::new(),
                SandboxLimits::default(),
            ))
            .expect("command")
        };
        let port = Some(port(&allowed));
        let output = run_with(Network::LoopbackAndBrowser { port });
        assert_eq!(
            output.exit_code,
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The same file is there for a command without a browser, so it was the rule that hid it.
        assert_eq!(run_with(Network::Loopback).exit_code, Some(3));
    }
}
