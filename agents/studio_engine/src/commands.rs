//! Commands Moon runs itself, always confined (ADR-24).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant},
};

use agent_sandbox::{Network, SandboxLimits, SandboxPolicy, Surroundings};
use agent_spi::{CancellationToken, SandboxCommand, SandboxOutput};
use anyhow::{Context as _, Result, bail, ensure};
use regex::{Captures, Regex};
use studio_core::model::CommandResult;

/// How long a project's install or test command may run (`FR-SES-05.AC2`).
pub const PROJECT_COMMAND_LIMIT: Duration = Duration::from_secs(20 * 60);
const OUTPUT_BYTES: usize = 1024 * 1024;
const OUTPUT_LINES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    LoopbackOnly,
    /// Loopback, plus the system services that `chrome-headless-shell` needs. Only for `app_run`.
    LoopbackAndBrowser,
    /// Only for the install and after-merge commands that the person approved. Tests are written by
    /// agents, so they get `LoopbackOnly`.
    Internet,
}

#[derive(Clone, Debug)]
pub struct ConfinedCommand {
    /// Run by `/bin/sh -c`.
    pub command: String,
    /// Where it starts. Also writable, unless it lies inside one of `writable`: then the command
    /// reaches it through that one.
    pub directory: PathBuf,
    /// Folders that nothing confined can replace, by their real paths, as `directory` is too. For a
    /// command in a worktree always the whole worktree. The `.git` at the root of the outermost ones
    /// stays read-only.
    pub writable: Vec<PathBuf>,
    /// More files and folders inside those that stay read-only. For a command that runs in the
    /// person's own checkout: the `.git` of its submodules, the whole folder of one that was not
    /// fetched, and `.git` and `HEAD` of a project that is a folder inside a repository. One that
    /// does not exist is protected by name on macOS; on Linux the command is refused.
    pub locked: Vec<PathBuf>,
    /// Where this project's package managers keep what they download, instead of in the home
    /// directory. Writable only with `Reach::Internet`: what a test could change here, a command
    /// with more rights would run. The after-merge command has a folder of its own.
    pub packages: PathBuf,
    /// What Go and uv have to write while a test or the app runs. Belongs to one thread. Without it
    /// both are pointed at `packages`.
    pub caches: Option<PathBuf>,
    /// Besides `Surroundings::unreadable`: `secret_files_in` of every checkout Studio knows, except
    /// the one the command runs in.
    pub unreadable: Vec<PathBuf>,
    /// On top of the short list that `agent_sandbox` keeps from Moon's own environment, and of
    /// `package_environment`. Nothing else is inherited: no `NODE_*`, no `SSL_CERT_*`, no vendor
    /// keys.
    pub environment: BTreeMap<String, String>,
    pub reach: Reach,
    pub limit: Duration,
}

impl ConfinedCommand {
    /// The install, test or after-merge command that the person approved for a project. `CI=1`
    /// stops test runners from waiting for changes. A command that has to download sets `reach`.
    pub fn project(command: String, directory: PathBuf, packages: PathBuf) -> Self {
        Self {
            command,
            directory,
            writable: Vec::new(),
            locked: Vec::new(),
            packages,
            caches: None,
            unreadable: Vec::new(),
            environment: BTreeMap::from([("CI".to_owned(), "1".to_owned())]),
            reach: Reach::LoopbackOnly,
            limit: PROJECT_COMMAND_LIMIT,
        }
    }
}

/// Where each package manager is told to keep its files, inside `packages`.
const PACKAGE_FOLDERS: &[(&str, &str)] = &[
    ("npm_config_cache", "npm"),
    ("npm_config_devdir", "node-gyp"),
    ("npm_config_store_dir", "pnpm/store"),
    ("npm_config_cache_dir", "pnpm/cache"),
    ("npm_config_state_dir", "pnpm/state"),
    ("pnpm_config_store_dir", "pnpm/store"),
    ("pnpm_config_cache_dir", "pnpm/cache"),
    ("pnpm_config_state_dir", "pnpm/state"),
    ("YARN_CACHE_FOLDER", "yarn/cache"),
    ("YARN_GLOBAL_FOLDER", "yarn/global"),
    ("COREPACK_HOME", "corepack"),
    ("BUN_INSTALL_CACHE_DIR", "bun"),
    ("CARGO_HOME", "cargo"),
    ("GOPATH", "go"),
    ("GOMODCACHE", "go/pkg/mod"),
    ("PIP_CACHE_DIR", "pip"),
    ("UV_PYTHON_INSTALL_DIR", "uv/python"),
    ("UV_TOOL_DIR", "uv/tools"),
    ("POETRY_CACHE_DIR", "poetry/cache"),
    ("POETRY_DATA_DIR", "poetry/data"),
    ("CYPRESS_CACHE_FOLDER", "cypress"),
    ("PUPPETEER_CACHE_DIR", "puppeteer"),
];
/// The two that Go and uv insist on writing to, also when they only use what is there.
const WRITTEN_FOLDERS: &[(&str, &str)] = &[("GOCACHE", "go-build"), ("UV_CACHE_DIR", "uv/cache")];
/// Copies instead of hard links, so that a file in a worktree is never the file in `packages`.
const COPY_FROM_PACKAGES: &[(&str, &str)] = &[
    ("npm_config_package_import_method", "clone-or-copy"),
    ("pnpm_config_package_import_method", "clone-or-copy"),
    ("UV_LINK_MODE", "clone"),
];

/// The variables that point each package manager at its own folder in `packages`. Absolute paths,
/// so both systems get the same. `writes` holds the two caches that have to be writable:
/// `packages` itself for an install, `caches` for a test, the scratch folder for an agent.
pub fn package_environment(packages: &Path, writes: &Path) -> BTreeMap<String, String> {
    let read = PACKAGE_FOLDERS.iter().map(|folder| (packages, folder));
    let written = WRITTEN_FOLDERS.iter().map(|folder| (writes, folder));
    let folders = read.chain(written).map(|(base, (name, folder))| {
        let folder = base.join(folder).to_string_lossy().into_owned();
        ((*name).to_owned(), folder)
    });
    let settings = COPY_FROM_PACKAGES
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
    folders.chain(settings).collect()
}

/// The `.env*` and key files of these checkouts, as absolute paths. Files that do not exist are
/// left out, so ask again before every run.
pub fn secret_files_in(checkouts: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for checkout in checkouts {
        found.extend(
            secret_files(checkout)
                .iter()
                .map(|file| checkout.join(file)),
        );
    }
    // A link that leads nowhere has nothing to hide, and nothing can be mounted over it.
    found.retain(|path| path.exists());
    found
}

/// The nearest directory up from `directory` that holds a `.git`, or `directory` itself.
pub(crate) fn repository_root(directory: &Path) -> &Path {
    directory
        .ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .unwrap_or(directory)
}

/// Everything that protects files is set up before the command starts. Afterwards nothing is removed,
/// renamed or written, because the command may have changed where a path leads.
///
/// `commit` goes into the result, so a stale result can be told from a fresh one. The output is
/// already masked (`SBR-23`).
///
/// A command that runs out of time has no exit code, which is not the same as a failure: there is
/// nothing in its output to fix.
pub async fn run(
    command: ConfinedCommand,
    commit: String,
    stop: CancellationToken,
) -> Result<CommandResult> {
    // One stream, so that errors stay next to what led to them.
    let mut arguments = ["/bin/sh", "-c", "exec /bin/sh -c \"$1\" 2>&1", "sh"]
        .map(str::to_owned)
        .to_vec();
    arguments.push(command.command.clone());
    let started = Instant::now();
    let (output, secrets) =
        confine(&command, arguments, &Opened::default(), OUTPUT_BYTES, &stop).await?;
    let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    // Masked first, so that the cut cannot leave half of a secret behind.
    let text = secrets.mask(&text);
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines
        .get(lines.len().saturating_sub(OUTPUT_LINES)..)
        .unwrap_or_default();
    Ok(CommandResult {
        command: command.command,
        commit,
        exit_code: output.exit_code,
        output_tail: tail.join("\n"),
        duration_ms,
    })
}

/// What `app_run` opens besides a `ConfinedCommand`. Moon made all of it, so no agent chose it.
#[derive(Debug, Default)]
pub(crate) struct Opened {
    pub readable: Vec<PathBuf>,
    /// The only port on this computer that the command may use, where the system can tell.
    pub port: Option<u16>,
}

/// Runs a program where `command` says, in place of its command line. What it printed is not masked
/// yet: the values to mask come with it.
pub(crate) async fn confine(
    command: &ConfinedCommand,
    program: Vec<String>,
    opened: &Opened,
    output_bytes: usize,
    stop: &CancellationToken,
) -> Result<(SandboxOutput, Secrets)> {
    let policy = policy(command, opened)?;
    // The app may live in a folder of a repository whose secret files are at the top.
    let root = repository_root(&command.directory);
    let folders = command.writable.iter().chain([&command.directory]);
    let folders: Vec<&Path> = folders.map(PathBuf::as_path).chain([root]).collect();
    let secrets = || folders.iter().flat_map(|it| Secrets::in_directory(it).0);
    let mut values: BTreeSet<String> = secrets().collect();
    let writes = match (command.reach, &command.caches) {
        (Reach::LoopbackOnly | Reach::LoopbackAndBrowser, Some(caches)) => caches,
        _ => &command.packages,
    };
    let mut environment = package_environment(&command.packages, writes);
    environment.extend(command.environment.clone());
    let mut arguments = Vec::new();
    for (name, value) in &environment {
        ensure!(
            !name.is_empty() && !name.contains('='),
            "{name:?} is not a name for a variable"
        );
        arguments.push(format!("{name}={value}"));
    }
    arguments.extend(program);
    let output = agent_sandbox::run(
        SandboxCommand {
            program: "/usr/bin/env".into(),
            arguments,
            working_directory: command.directory.clone(),
        },
        &policy,
        stop,
        SandboxLimits {
            timeout: command.limit,
            output_bytes,
        },
    )
    .await?;
    // Again, because a setup script may have made one.
    values.extend(secrets());
    Ok((output, Secrets(values.into_iter().collect())))
}

fn policy(command: &ConfinedCommand, opened: &Opened) -> Result<SandboxPolicy> {
    let surroundings = Surroundings::current()?;
    let home = surroundings
        .home
        .canonicalize()
        .context("Cannot open the home directory")?;
    let open = |path: &Path| {
        let path = path
            .canonicalize()
            .with_context(|| format!("Cannot open {}", path.display()))?;
        ensure!(
            !home.starts_with(&path),
            "{} holds the home directory, which commands may not write to",
            path.display()
        );
        anyhow::Ok(path)
    };
    let paths = command.writable.iter().chain([&command.directory]);
    let paths = paths.map(|path| Ok((path, open(path)?)));
    let paths = paths.collect::<Result<Vec<_>>>()?;
    let (same, other): (Vec<_>, Vec<_>) = paths.into_iter().partition(|(path, real)| *path == real);
    let mut writable: Vec<PathBuf> = same.into_iter().map(|(_, real)| real).collect();
    for (path, real) in other {
        // macOS opens a folder whatever way the accents of its name are written. An agent can also
        // put a link where a folder of its worktree was. That is refused, and if it does so right
        // now, the link still opens nothing outside the worktree.
        let inside = |root: &PathBuf| path.starts_with(root) && real.starts_with(root);
        ensure!(
            writable.iter().any(inside) && !path.ancestors().any(Path::is_symlink),
            "{} leads through a link",
            path.display()
        );
    }
    // Only the outermost ones are opened by name. What lies inside can still become a link before
    // the sandbox starts, and then leads nowhere that the command may write.
    let all = writable.clone();
    writable.retain(|path| !all.iter().any(|it| it != path && path.starts_with(it)));

    let mut read_only = Vec::new();
    let mut pinned = Vec::new();
    // Linux can only protect what exists, so there a root without a `.git` stays without one.
    let roots = writable.iter().map(|root| root.join(".git"));
    let roots = roots.filter(|git| cfg!(target_os = "macos") || git.exists() || git.is_symlink());
    for path in roots.chain(command.locked.iter().cloned()) {
        let (path, parents) = lock(&path, &writable)?;
        read_only.push(path);
        pinned.extend(parents);
    }
    // A folder in its own right inside a protected one would be writable again.
    pinned.retain(|folder| !read_only.iter().any(|path| folder.starts_with(path)));
    writable.extend(pinned);

    let installs = command.reach == Reach::Internet;
    std::fs::create_dir_all(&command.packages)
        .with_context(|| format!("Cannot create {}", command.packages.display()))?;
    let packages = open(&command.packages)?;
    let mut readable = opened.readable.clone();
    if installs {
        writable.push(packages);
    } else {
        // Also when they lie inside a folder that the command writes to.
        read_only.push(packages.clone());
        readable.push(packages);
        if let Some(caches) = &command.caches {
            std::fs::create_dir_all(caches)
                .with_context(|| format!("Cannot create {}", caches.display()))?;
            writable.push(open(caches)?);
        }
    }

    let mut unreadable = surroundings.unreadable();
    unreadable.extend(command.unreadable.iter().cloned());
    let policy = SandboxPolicy {
        writable,
        read_only_within_writable: read_only,
        unreadable,
        readable,
        cargo_target: None,
        network: match command.reach {
            Reach::LoopbackOnly => Network::Loopback,
            Reach::LoopbackAndBrowser => Network::LoopbackAndBrowser { port: opened.port },
            Reach::Internet => Network::Internet,
        },
    };
    Ok(policy)
}

/// The path that a read-only rule names, and the folders between it and the folder that the command
/// writes to. Those become writable in their own right, which keeps the command from renaming one
/// and putting something else where the protected path was.
fn lock(path: &Path, writable: &[PathBuf]) -> Result<(PathBuf, Vec<PathBuf>)> {
    // The outermost one, so that no folder below it is left free to be renamed.
    let inside = path.ancestors().skip(1).filter_map(|folder| {
        let root = folder.canonicalize().ok()?;
        writable.contains(&root).then_some((folder, root))
    });
    let (folder, root) = inside
        .last()
        .with_context(|| format!("The command does not write to where {} is", path.display()))?;
    let relative = path.strip_prefix(folder)?;
    let real = root.join(relative);
    // A link among the folders is refused by the sandbox, which is given each of them as writable.
    ensure!(
        !real.is_symlink(),
        "{} is a link, so Moon cannot protect it",
        real.display()
    );
    let folders = relative.ancestors().skip(1);
    let folders = folders.filter(|folder| !folder.as_os_str().is_empty());
    Ok((real, folders.map(|folder| root.join(folder)).collect()))
}

/// Replaces the values of copied secret files and common key shapes with `[secret]`.
#[derive(Clone, Debug, Default)]
pub struct Secrets(pub Vec<String>);

/// Keys that can be recognised without knowing the project.
static KEY_SHAPES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(-----END [A-Z ]*PRIVATE KEY-----|\z)",
        r"\bsk-[A-Za-z0-9_-]{20,}",
        r"\b[sr]k_(live|test)_[A-Za-z0-9]{16,}",
        r"\bgh[pousr]_[A-Za-z0-9]{30,}",
        r"\bgithub_pat_[A-Za-z0-9_]{30,}",
        r"\bglpat-[A-Za-z0-9_-]{20,}",
        r"\bnpm_[A-Za-z0-9]{36}",
        r"\b(AKIA|ASIA)[0-9A-Z]{16}\b",
        r"\bAIza[0-9A-Za-z_-]{35}",
        r"\bxox[abprs]-[A-Za-z0-9-]{10,}",
        r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).expect("a valid pattern"))
    .collect()
});

/// The password of an address such as `postgres://user:password@host`.
static ADDRESS_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?P<before>[a-zA-Z][a-zA-Z0-9+.-]*://[^/\s:@"']*:)(?P<password>[^\s"']+)@"#)
        .expect("a valid pattern")
});

/// Settings so common that hiding them would only make the output hard to read.
const NOT_SECRET: &[&str] = &["development", "production", "localhost", "127.0.0.1"];

impl Secrets {
    pub fn mask(&self, text: &str) -> String {
        let mut values: Vec<&str> = self
            .0
            .iter()
            .map(String::as_str)
            .filter(|value| value.len() >= 6 && !NOT_SECRET.contains(value))
            .collect();
        // Longest first, or a value that holds another would be left half shown.
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        let text = values.into_iter().fold(text.to_string(), |text, value| {
            text.replace(value, "[secret]")
        });
        let text = KEY_SHAPES.iter().fold(text, |text, shape| {
            shape.replace_all(&text, "[secret]").into_owned()
        });
        ADDRESS_PASSWORD
            .replace_all(&text, |found: &Captures| {
                // `http://localhost:3000/@vite/client` has a port there, not a password.
                let port = found["password"].split('/').next().unwrap_or_default();
                if port.len() < found["password"].len() && port.parse::<u16>().is_ok() {
                    found[0].to_owned()
                } else {
                    format!("{}[secret]@", &found["before"])
                }
            })
            .into_owned()
    }

    /// The values in files that hold secrets, `relative` to `directory`. A file that cannot be
    /// read without following a link adds nothing. One with a second name still counts: what it
    /// holds goes no further than this list.
    pub fn from_files(directory: &Path, relative: &[PathBuf]) -> Self {
        let mut values = Vec::new();
        for path in relative {
            match confined::read(directory, path, false) {
                Ok((contents, _)) => {
                    values_in(path, &String::from_utf8_lossy(&contents), &mut values)
                }
                Err(error) => log::debug!("Cannot mask what {} holds: {error}", path.display()),
            }
        }
        Self(values)
    }

    /// The same for every such file in `directory` and near its top.
    pub fn in_directory(directory: &Path) -> Self {
        Self::from_files(directory, &secret_files(directory))
    }
}

/// Whether a file's name says that it holds keys or passwords.
pub(crate) fn looks_secret(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    if [".example", ".sample", ".template", ".dist"]
        .iter()
        .any(|ending| name.ends_with(ending))
    {
        return false;
    }
    name == ".env"
        || name.starts_with(".env.")
        || name.starts_with(".env-")
        || matches!(
            name.as_str(),
            "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519"
        )
        || name.ends_with(".env")
        || matches!(name.as_str(), ".envrc" | ".npmrc" | ".pypirc" | ".netrc")
        || [".pem", ".key", ".p12", ".pfx", ".keystore", ".tfvars"]
            .iter()
            .any(|ending| name.ends_with(ending))
        || ([".json", ".yml", ".yaml", ".toml"]
            .iter()
            .any(|ending| name.ends_with(ending))
            && [
                "secret",
                "credential",
                "service-account",
                "service_account",
                "serviceaccount",
            ]
            .iter()
            .any(|word| name.contains(word)))
}

/// Directories that hold other people's files or build output.
pub(crate) const HEAVY_DIRECTORIES: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "vendor",
    ".venv",
    "venv",
    "dist",
    "build",
    ".next",
    "__pycache__",
];

/// Relative paths of the files under `directory`, a few levels deep, that look secret.
pub(crate) fn secret_files(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![(PathBuf::new(), 0)];
    while let Some((relative, depth)) = pending.pop() {
        let entries = match std::fs::read_dir(directory.join(&relative)) {
            Ok(entries) => entries,
            Err(error) => {
                log::debug!("Cannot look for secrets in {}: {error}", relative.display());
                continue;
            }
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = relative.join(entry.file_name());
            if kind.is_dir() {
                let heavy = entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| HEAVY_DIRECTORIES.contains(&name));
                if !heavy && depth < 3 {
                    pending.push((path, depth + 1));
                }
            } else if looks_secret(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// The values that a secret file holds, whatever its format.
fn values_in(path: &Path, contents: &str, values: &mut Vec<String>) {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    if extension == "json"
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(contents)
    {
        strings_in(&value, values);
        return;
    }
    let name = path.file_name().and_then(|name| name.to_str());
    if name == Some(".netrc") {
        let words: Vec<&str> = contents.split_whitespace().collect();
        let pairs = words.windows(2).filter_map(|pair| match pair {
            ["password" | "account", value] => Some((*value).to_owned()),
            _ => None,
        });
        values.extend(pairs);
        return;
    }
    if matches!(extension, "pem" | "key") || name.is_some_and(|name| name.starts_with("id_")) {
        values.extend(
            contents
                .lines()
                .map(str::trim)
                .filter(|line| line.len() >= 16 && !line.starts_with("-----"))
                .map(str::to_owned),
        );
        return;
    }
    let mut lines = contents.lines();
    while let Some(line) = lines.next() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let separator = if matches!(extension, "yml" | "yaml") {
            ':'
        } else {
            '='
        };
        let Some((_, value)) = line.split_once(separator) else {
            continue;
        };
        let value = value.trim();
        let Some(quote) = value
            .chars()
            .next()
            .filter(|quote| matches!(quote, '"' | '\''))
        else {
            let value = value.split_once(" #").map_or(value, |(value, _)| value);
            values.push(value.trim_end().to_owned());
            continue;
        };
        let value = value.get(1..).unwrap_or_default();
        let mut before = ' ';
        let end = value.find(|character| {
            let closes = character == quote && before != '\\';
            before = character;
            closes
        });
        if let Some(value) = end.and_then(|end| value.get(..end)) {
            values.push(value.replace(&format!("\\{quote}"), &quote.to_string()));
            values.push(value.to_owned());
            continue;
        }
        // A quoted value can run over several lines, and output may show any one of them.
        values.push(value.to_owned());
        for line in lines.by_ref() {
            match line.split_once(quote) {
                Some((line, _)) => {
                    values.push(line.to_owned());
                    break;
                }
                None => values.push(line.to_owned()),
            }
        }
    }
}

fn strings_in(value: &serde_json::Value, values: &mut Vec<String>) {
    match value {
        serde_json::Value::String(string) => {
            values.extend(string.lines().map(str::to_owned));
        }
        serde_json::Value::Array(items) => {
            for item in items {
                strings_in(item, values);
            }
        }
        serde_json::Value::Object(fields) => {
            for field in fields.values() {
                strings_in(field, values);
            }
        }
        _ => {}
    }
}

// Where an agent can write, Moon reads, writes and copies only through the three functions below
// (ADR-24). They take a directory that Moon chose and a path inside it, and no part of that path
// may be a link.

/// More than the largest recording. A file with a hole can claim any size without using the disk.
const LARGEST_FILE: u64 = 64 << 20;

/// The contents of a regular file that has no other name. A hard link could be a second name of a
/// file that the agent may not read.
pub fn read_file(directory: &Path, relative: &Path) -> Result<Vec<u8>> {
    confined::read(directory, relative, true).map(|(contents, _)| contents)
}

/// Puts a new file in place of whatever has the name, so that what the name led to stays as it
/// was. Creates the directories in between. What was there stays until the new file is complete.
pub fn write_file(directory: &Path, relative: &Path, contents: &[u8]) -> Result<()> {
    confined::write(directory, relative, contents, 0o644)
}

/// Copies one file from a directory to the same place in another, with its permissions.
pub fn copy_file(from: &Path, to: &Path, relative: &Path) -> Result<()> {
    let (contents, mode) = confined::read(from, relative, true)?;
    confined::write(to, relative, &contents, mode)
}

fn names(relative: &Path) -> Result<(Vec<&std::ffi::OsStr>, &std::ffi::OsStr)> {
    let mut names = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => names.push(name),
            Component::CurDir => {}
            _ => bail!("{} leaves its directory", relative.display()),
        }
    }
    let name = names
        .pop()
        .with_context(|| format!("{:?} names no file", relative.display()))?;
    Ok((names, name))
}

#[cfg(unix)]
mod confined {
    use std::{
        ffi::{CString, OsStr},
        fs::File,
        io::{Read as _, Write as _},
        os::{
            fd::{AsRawFd as _, FromRawFd as _},
            unix::{
                ffi::OsStrExt as _,
                fs::{MetadataExt as _, PermissionsExt as _},
            },
        },
        path::Path,
    };

    use anyhow::{Context as _, Result, ensure};

    use super::LARGEST_FILE;

    fn open_at(parent: &File, name: &OsStr, flags: libc::c_int) -> std::io::Result<File> {
        let name = CString::new(name.as_bytes())?;
        // SAFETY: the name is a valid C string, and the descriptor is new and owned by no one.
        unsafe {
            let descriptor = libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            );
            if descriptor < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(File::from_raw_fd(descriptor))
        }
    }

    fn open_parent(directory: &Path, names: &[&OsStr], create: bool) -> Result<File> {
        let mut parent = File::open(directory)
            .with_context(|| format!("Cannot open {}", directory.display()))?;
        for name in names {
            if create {
                let name = CString::new(name.as_bytes())?;
                // SAFETY: the name is a valid C string.
                let result = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755) };
                let error = std::io::Error::last_os_error();
                ensure!(
                    result == 0 || error.kind() == std::io::ErrorKind::AlreadyExists,
                    "Cannot create a directory in {}: {error}",
                    directory.display()
                );
            }
            parent = open_at(&parent, name, libc::O_RDONLY | libc::O_DIRECTORY)
                .with_context(|| format!("{name:?} is not a directory of its own"))?;
        }
        Ok(parent)
    }

    /// With `only_name`, a file that has a second name is refused.
    pub(super) fn read(
        directory: &Path,
        relative: &Path,
        only_name: bool,
    ) -> Result<(Vec<u8>, u32)> {
        let (parents, name) = super::names(relative)?;
        let parent = open_parent(directory, &parents, false)?;
        // Opening a pipe would otherwise wait for someone to write to it.
        let file = open_at(&parent, name, libc::O_RDONLY | libc::O_NONBLOCK)
            .with_context(|| format!("Cannot open {}", relative.display()))?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && (metadata.nlink() == 1 || !only_name),
            "{} is not a file of its own",
            relative.display()
        );
        let mut contents = Vec::new();
        if metadata.len() <= LARGEST_FILE {
            file.take(LARGEST_FILE + 1).read_to_end(&mut contents)?;
        }
        ensure!(
            metadata.len() <= LARGEST_FILE && contents.len() as u64 <= LARGEST_FILE,
            "{} is too large",
            relative.display()
        );
        Ok((contents, metadata.permissions().mode() & 0o777))
    }

    pub(super) fn write(
        directory: &Path,
        relative: &Path,
        contents: &[u8],
        mode: u32,
    ) -> Result<()> {
        let (parents, name) = super::names(relative)?;
        let parent = open_parent(directory, &parents, true)?;
        let name = CString::new(name.as_bytes())?;
        let new = format!(".moon-{:032x}", rand::random::<u128>());
        let mut file = open_at(
            &parent,
            OsStr::new(&new),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        )
        .with_context(|| format!("Cannot create {}", relative.display()))?;
        let new = CString::new(new)?;
        let folder = parent.as_raw_fd();
        let written = file
            .write_all(contents)
            .and_then(|()| file.set_permissions(std::fs::Permissions::from_mode(mode)))
            .and_then(|()| {
                // SAFETY: both names are valid C strings. This replaces a link, never what it leads
                // to.
                match unsafe { libc::renameat(folder, new.as_ptr(), folder, name.as_ptr()) } {
                    0 => Ok(()),
                    _ => Err(std::io::Error::last_os_error()),
                }
            });
        if written.is_err() {
            // SAFETY: the name is a valid C string.
            unsafe { libc::unlinkat(folder, new.as_ptr(), 0) };
        }
        written.with_context(|| format!("Cannot write {}", relative.display()))?;
        Ok(())
    }
}

#[cfg(not(unix))]
mod confined {
    use std::path::Path;

    use anyhow::{Result, bail};

    pub(super) fn read(_: &Path, _: &Path, _: bool) -> Result<(Vec<u8>, u32)> {
        bail!("Studio cannot confine files on this computer")
    }

    pub(super) fn write(_: &Path, _: &Path, _: &[u8], _: u32) -> Result<()> {
        bail!("Studio cannot confine files on this computer")
    }
}
