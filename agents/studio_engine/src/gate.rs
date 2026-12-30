//! `StudioGate`: the permission gate of one agent run (ADR-24).

use std::{
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

use agent_sandbox::{
    Surroundings,
    protected_paths::{ProtectedPath, classify_name, classify_path},
};
use agent_spi::{
    AgentMode, CancellationToken, PermissionDecision, PermissionGate, PermissionKind,
    PermissionRequest,
};
use anyhow::{Context as _, Result, ensure};
use futures::{
    FutureExt as _,
    channel::{mpsc, oneshot},
};
use serde_json::{Map, Value};
use studio_core::{
    model::{AgentRunId, AllowCard},
    policy::{self, Action, ChangedFile, ChangedFileKind, PolicyLine, Territory, Verdict},
    tools::SERVER_NAME,
};
use util::paths::PathExt as _;

use crate::git::{DiffFile, SAFE_CONFIG};

/// A request that needs the person. The gate waits on `answer` for as long as it takes; dropping
/// the sender means `Cancelled`.
pub struct GateAsk {
    pub card: AllowCard,
    pub answer: oneshot::Sender<bool>,
}

/// One line of the run log for every request, also for the ones that were allowed. When the person
/// refuses, a second line with `Deny` follows the one with `Ask`, so counting `Deny` counts every
/// refusal the agent got (`E-21`).
#[derive(Clone, Debug)]
pub struct GateRecord {
    pub what: String,
    pub verdict: Verdict,
}

pub struct StudioGate {
    pub territory: Territory,
    /// Exact command strings from `approved_commands`. They count only in the worktree itself: the
    /// same words in another folder can run something else. A compound command asks every time,
    /// even when it is listed (`FR-CARD-09.AC4`).
    pub approved_commands: Vec<String>,
    pub asks: mpsc::UnboundedSender<GateAsk>,
    pub records: mpsc::UnboundedSender<GateRecord>,
}

/// Turns a request into an `Action`: real paths, `PP-10` commands, secrets, tools hidden in
/// `PermissionKind::Other`. An edit of several files is several actions, so it is `Unknown` here;
/// the gate reads each file.
pub fn read_request(request: &PermissionRequest) -> Action {
    let mut actions = read_actions(request, &[&request.cwd]);
    match (actions.pop(), actions.is_empty()) {
        (Some(action), true) => action,
        _ => unknown("Edit several files"),
    }
}

fn unknown(title: impl Into<String>) -> Action {
    Action::Unknown {
        title: title.into(),
    }
}

/// Never empty. `roots` are the folders where the agent may delete files.
fn read_actions(request: &PermissionRequest, roots: &[&Path]) -> Vec<Action> {
    let cwd = request.cwd.as_path();
    let action = match &request.kind {
        PermissionKind::Exec { command, .. } if command.trim().is_empty() => {
            unknown("A command that was not named")
        }
        PermissionKind::Exec { command, argv } => {
            let reading = shell::read(command, argv.as_deref(), cwd, roots);
            Action::Command {
                command: command.clone(),
                forbidden: reading.forbidden,
                // The CLI asks only for what its own sandbox does not let through.
                wants_out: !request.contained || !reading.understood,
            }
        }
        PermissionKind::Edit { paths } if !paths.is_empty() => {
            return paths
                .iter()
                .map(|path| match requested_path(cwd, path) {
                    Some(path) => Action::Write { path },
                    None => unknown(format!("Edit {}", path.display())),
                })
                .collect();
        }
        PermissionKind::Edit { .. } => unknown("Edit files that were not named"),
        PermissionKind::Network { host } => network(host),
        PermissionKind::Mcp { server, tool } if server == SERVER_NAME => {
            Action::MoonTool { tool: tool.clone() }
        }
        PermissionKind::Mcp { server, tool } => unknown(format!("{server}: {tool}")),
        PermissionKind::Other { title, detail } => {
            let input = serde_json::from_str::<Value>(detail).unwrap_or_default();
            match title.as_str() {
                "Read" | "Glob" | "Grep" => read_files(title, &input, cwd, roots),
                "WebSearch" => Some(Action::WebSearch),
                "SandboxNetworkAccess" => input.get("host").and_then(Value::as_str).map(network),
                _ => None,
            }
            // What comes after the first line is the agent's own explanation.
            .unwrap_or_else(|| match detail.lines().next() {
                Some(line) => unknown(format!("{title}: {line}")),
                None => unknown(title),
            })
        }
        PermissionKind::Question { prompt } => unknown(prompt),
        _ => unknown("A request Moon does not know"),
    };
    vec![action]
}

/// Codex puts a sentence or `*` here when it does not name a host.
fn network(host: &str) -> Action {
    if host.is_empty() || host == "*" || host.contains(char::is_whitespace) {
        unknown("Use the network")
    } else {
        Action::Network { host: host.into() }
    }
}

fn read_files(tool: &str, input: &Value, cwd: &Path, roots: &[&Path]) -> Option<Action> {
    let text = |field: &str| input.get(field).and_then(Value::as_str);
    let mut asked = PathBuf::from(match tool {
        "Read" => text("file_path")?,
        _ => text("path").unwrap_or("."),
    });
    let mut secret = false;
    if tool == "Glob" {
        // The part before the first wildcard is a folder, and it may lead anywhere.
        let mut parts = Path::new(text("pattern")?).components();
        asked.extend(parts.by_ref().take_while(|part| {
            !part
                .as_os_str()
                .to_string_lossy()
                .contains(['*', '?', '[', '{'])
        }));
        if parts.any(|part| part.as_os_str() == "..") {
            return None;
        }
    } else if let Some(names) = text("glob") {
        // A glob makes the search open files that it would skip otherwise.
        secret = names
            .split(['{', ',', '}'])
            .any(|name| is_secret(&name.into()));
    }
    let path = requested_path(cwd, &asked)?;
    let is_inside = roots.iter().any(|root| path.starts_with(root));
    Some(Action::Read {
        secret: secret
            || is_secret(&asked)
            || is_secret(&path)
            || !is_inside && is_private_place(&path),
        path,
    })
}

/// The keys, sign-ins and histories that Moon's sandbox hides from every command. Moon's own data
/// is one of them, and a worktree may lie in it, so ask only about paths outside the worktree.
fn is_private_place(path: &Path) -> bool {
    match Surroundings::current() {
        Ok(surroundings) => surroundings.unreadable().iter().any(|private| {
            path.starts_with(private)
                || real_path(private).is_some_and(|private| path.starts_with(private))
        }),
        Err(error) => {
            log::error!("studio: cannot tell which files are private: {error:#}");
            true
        }
    }
}

/// The real path of what a tool named, or `None` when it cannot be known.
fn requested_path(cwd: &Path, path: &Path) -> Option<PathBuf> {
    // Some tools take `~` for the home directory, others for a name.
    let is_clear = !path.as_os_str().is_empty() && !path.to_string_lossy().starts_with('~');
    is_clear.then(|| real_path(&cwd.join(path))).flatten()
}

/// Follows every link in the part that exists and appends the rest. `None` when the rest contains
/// `..`, or a link that leads to nothing yet: writing there creates a file somewhere else.
fn real_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut existing = path;
    let mut rest = Vec::new();
    loop {
        match existing.canonicalize() {
            Ok(mut real) => {
                real.extend(rest.iter().rev());
                return Some(real);
            }
            Err(error)
                if error.kind() == ErrorKind::NotFound
                    && std::fs::symlink_metadata(existing).is_err() =>
            {
                rest.push(existing.file_name()?);
                existing = existing.parent()?;
            }
            Err(_) => return None,
        }
    }
}

fn describe(action: &Action) -> String {
    match action {
        Action::Read { path, .. } | Action::Write { path } => path.display().to_string(),
        Action::Command { command, .. } => command.clone(),
        Action::Network { host } => host.clone(),
        Action::WebSearch => "Search the web".into(),
        Action::MoonTool { tool } => tool.clone(),
        Action::Unknown { title } => title.clone(),
    }
}

impl StudioGate {
    /// The strictest verdict over everything the request touches.
    fn judge(&self, request: &PermissionRequest) -> (String, Verdict) {
        let roots = [
            self.territory.worktree.as_path(),
            self.territory.scratch.as_path(),
        ];
        let actions = read_actions(request, &roots);
        let what = actions.iter().map(describe).collect::<Vec<_>>().join(", ");
        let verdict = actions
            .iter()
            .map(|action| policy::decide(action, &self.territory))
            .reduce(|strictest, verdict| {
                if strictness(&verdict) > strictness(&strictest) {
                    verdict
                } else {
                    strictest
                }
            })
            .unwrap_or(Verdict::Ask(PolicyLine::Pp08));
        if matches!(verdict, Verdict::Ask(_)) && self.is_approved(request, &roots) {
            return (what, Verdict::Allow(PolicyLine::Pp06));
        }
        (what, verdict)
    }

    fn is_approved(&self, request: &PermissionRequest, roots: &[&Path]) -> bool {
        let PermissionKind::Exec { command, argv } = &request.kind else {
            return false;
        };
        self.approved_commands.contains(command)
            && real_path(&request.cwd).as_ref() == Some(&self.territory.worktree)
            && shell::read(command, argv.as_deref(), &request.cwd, roots).is_simple()
    }

    fn record(&self, what: &str, verdict: Verdict) {
        let record = GateRecord {
            what: what.into(),
            verdict,
        };
        if self.records.unbounded_send(record).is_err() {
            log::warn!("studio: the run log is closed, so a permission request is not in it");
        }
    }

    fn deny(&self, what: &str, line: PolicyLine, reason: &str) -> PermissionDecision {
        self.record(what, Verdict::Deny(line, reason.into()));
        PermissionDecision::Deny {
            reason: Some(reason.into()),
        }
    }
}

fn strictness(verdict: &Verdict) -> u8 {
    match verdict {
        Verdict::Allow(_) => 0,
        Verdict::Ask(_) => 1,
        Verdict::Deny(..) => 2,
    }
}

#[async_trait::async_trait]
impl PermissionGate for StudioGate {
    async fn decide(
        &self,
        request: PermissionRequest,
        _mode: AgentMode,
        cancel: CancellationToken,
    ) -> PermissionDecision {
        if cancel.is_cancelled() {
            return PermissionDecision::Cancelled;
        }
        let (what, verdict) = self.judge(&request);
        let line = match verdict {
            Verdict::Allow(_) => {
                self.record(&what, verdict);
                return PermissionDecision::AllowOnce;
            }
            Verdict::Deny(line, reason) => return self.deny(&what, line, &reason),
            Verdict::Ask(line) => line,
        };
        // `RunControls::session_id` is the only place where a request says which run it is from.
        let agent_run = request
            .session_id
            .strip_prefix("studio-")
            .and_then(|id| id.parse().ok())
            .map(AgentRunId);
        let Some(agent_run) = agent_run else {
            return self.deny(&what, line, "Moon cannot tell which agent run is asking.");
        };
        let (answer, answered) = oneshot::channel();
        let card = AllowCard {
            agent_run,
            line,
            what: what.clone(),
            after_the_fact: false,
        };
        if self.asks.unbounded_send(GateAsk { card, answer }).is_err() {
            return self.deny(&what, line, "Moon cannot ask the person right now.");
        }
        self.record(&what, Verdict::Ask(line));
        let answer = futures::select_biased! {
            _ = cancel.cancelled().fuse() => return PermissionDecision::Cancelled,
            answer = answered.fuse() => answer,
        };
        match answer {
            Ok(true) => PermissionDecision::AllowOnce,
            Ok(false) => self.deny(
                &what,
                line,
                "The person did not allow this. Find another way, or call `finish` and say why \
                 you cannot go on.",
            ),
            Err(oneshot::Canceled) => PermissionDecision::Cancelled,
        }
    }
}

/// Files that only name libraries, whatever is in them (`PP-04`).
const LIBRARY_FILES: &[&str] = &[
    "bun.lock",
    "bun.lockb",
    "cargo.lock",
    "composer.lock",
    "gemfile.lock",
    "go.mod",
    "go.sum",
    "npm-shrinkwrap.json",
    "package-lock.json",
    "package.resolved",
    "pdm.lock",
    "pipfile.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "pubspec.lock",
    "pubspec.yaml",
    "uv.lock",
    "yarn.lock",
];

/// Build scripts and CI that `protected_paths` does not list (`PP-05`).
const RUN_BY_TOOLS: &[&str] = &[
    ".circleci",
    ".lefthook.json",
    ".lefthook.toml",
    ".lefthook.yaml",
    ".lefthook.yml",
    ".npmrc",
    ".pnpmfile.cjs",
    ".travis.yml",
    ".yarnrc.yml",
    "azure-pipelines.yml",
    "bitbucket-pipelines.yml",
    "build.gradle",
    "build.gradle.kts",
    "cmakelists.txt",
    "gemfile",
    "jenkinsfile",
    "lefthook.json",
    "lefthook.toml",
    "package.swift",
    "pnpm-workspace.yaml",
    "pom.xml",
    "rakefile",
    "settings.gradle",
    "settings.gradle.kts",
    "setup.py",
];

const AGENT_SETTINGS: &[&str] = &[
    ".agents",
    ".cursor",
    ".cursorrules",
    ".gemini",
    "agents.md",
    "agents.override.md",
    "claude.local.md",
    "claude.md",
    "copilot-instructions.md",
    "gemini.md",
];

/// The keys of `package.json` and `composer.json` that name libraries or only describe the
/// package. Any other key may run something, now or in a later version of a tool.
const QUIET_KEYS: &[&str] = &[
    "author",
    "browser",
    "bugs",
    "bundleDependencies",
    "bundledDependencies",
    "contributors",
    "dependencies",
    "description",
    "devDependencies",
    "engines",
    "exports",
    "files",
    "homepage",
    "keywords",
    "license",
    "main",
    "module",
    "name",
    "optionalDependencies",
    "overrides",
    "peerDependencies",
    "peerDependenciesMeta",
    "private",
    "repository",
    "require",
    "require-dev",
    "resolutions",
    "type",
    "types",
    "version",
];

/// Kinds for `policy::audit`. Reads both sides of `package.json` and of the other manifests to
/// tell a new library from a new script (`PP-04` against `PP-05`).
pub async fn classify_changes(
    worktree: &Path,
    since: &str,
    files: &[DiffFile],
) -> Result<Vec<ChangedFile>> {
    let root = worktree
        .canonicalize()
        .with_context(|| format!("Cannot open {}", worktree.display()))?;
    let links = links(&root, since, files).await?;
    let mut changed = Vec::new();
    for file in files {
        let mut kind = kind_of(&root, since, file, &file.path).await?;
        for (step, link) in &links {
            // The same file has a second name, and tools may know it by that one.
            if let Ok(rest) = file.path.strip_prefix(step) {
                let name = link.iter().chain(rest).collect::<PathBuf>();
                let other = kind_of(&root, since, file, &name).await?;
                if weight(other) > weight(kind) {
                    kind = other;
                }
            }
        }
        if kind == ChangedFileKind::Ordinary
            && !file.is_new
            && agent_evidence::is_test_file(&file.path)
        {
            kind = ChangedFileKind::ExistingTest;
        }
        changed.push(ChangedFile {
            path: file.path.clone(),
            kind,
        });
    }
    Ok(changed)
}

fn weight(kind: ChangedFileKind) -> u8 {
    match kind {
        ChangedFileKind::Ordinary => 0,
        ChangedFileKind::ExistingTest => 1,
        ChangedFileKind::Dependencies => 2,
        ChangedFileKind::RunsSomewhere => 3,
        ChangedFileKind::AgentSettings => 4,
    }
}

/// The kind of `file` for a tool that opens it as `name`.
async fn kind_of(
    root: &Path,
    since: &str,
    file: &DiffFile,
    name: &Path,
) -> Result<ChangedFileKind> {
    let kind = kind_by_name(root, name);
    if kind == ChangedFileKind::Dependencies
        && !changes_only_libraries(root, since, file, name).await?
    {
        return Ok(ChangedFileKind::RunsSomewhere);
    }
    Ok(kind)
}

/// `Dependencies` for a manifest means that its two sides still have to be compared.
fn kind_by_name(root: &Path, relative: &Path) -> ChangedFileKind {
    let from_protected = |protected| match protected {
        ProtectedPath::AgentSettings => ChangedFileKind::AgentSettings,
        ProtectedPath::Build | ProtectedPath::Git | ProtectedPath::Automation => {
            ChangedFileKind::RunsSomewhere
        }
        ProtectedPath::LockedTest => ChangedFileKind::ExistingTest,
    };
    let names = relative
        .components()
        .map(|part| folded(&part.as_os_str().to_string_lossy()))
        .collect::<Vec<_>>();
    if names
        .iter()
        .any(|name| AGENT_SETTINGS.contains(&name.as_str()))
    {
        return ChangedFileKind::AgentSettings;
    }
    if names
        .iter()
        .any(|name| RUN_BY_TOOLS.contains(&name.as_str()))
    {
        return ChangedFileKind::RunsSomewhere;
    }
    let path = root.join(relative);
    // A folder such as `.github/workflows` decides for every file in it, also for a manifest.
    let folder = path.parent().and_then(|folder| classify_name(root, folder));
    if let Some(protected) = folder {
        return from_protected(protected);
    }
    let name = names.last().map(String::as_str).unwrap_or_default();
    let is_requirements = name.starts_with("requirements") && name.ends_with(".txt");
    if LIBRARY_FILES.contains(&name) || is_requirements || Manifest::of(name).is_some() {
        return ChangedFileKind::Dependencies;
    }
    classify_path(root, &path).map_or(ChangedFileKind::Ordinary, from_protected)
}

/// Going through upper case makes the same names equal that macOS treats as equal.
fn folded(name: &str) -> String {
    name.to_uppercase().to_lowercase()
}

#[derive(Clone, Copy)]
enum Manifest {
    Json,
    Cargo,
    Pipfile,
    Python,
}

impl Manifest {
    fn of(folded_name: &str) -> Option<Self> {
        match folded_name {
            "package.json" | "composer.json" => Some(Self::Json),
            "cargo.toml" => Some(Self::Cargo),
            "pipfile" => Some(Self::Pipfile),
            "pyproject.toml" => Some(Self::Python),
            _ => None,
        }
    }

    /// Everything in the file except the libraries. `None` when Moon cannot read it, and then the
    /// person has to look.
    fn without_libraries(self, text: &str) -> Option<Map<String, Value>> {
        let libraries: &[&str] = match self {
            Self::Json => {
                let mut keys = match text {
                    "" => Map::new(),
                    text => serde_json::from_str(text).ok()?,
                };
                keys.retain(|key, _| !QUIET_KEYS.contains(&key.as_str()));
                return Some(keys);
            }
            Self::Cargo => &[
                "build-dependencies",
                "dependencies",
                "dev-dependencies",
                "target.*.build-dependencies",
                "target.*.dependencies",
                "target.*.dev-dependencies",
                "workspace.dependencies",
            ],
            Self::Pipfile => &["dev-packages", "packages"],
            Self::Python => &[
                "dependency-groups",
                "project.dependencies",
                "project.optional-dependencies",
                "tool.poetry.dependencies",
                "tool.poetry.dev-dependencies",
                "tool.poetry.group.*.dependencies",
            ],
        };
        let mut tables = toml::from_str(text).ok()?;
        for path in libraries {
            remove(&mut tables, path);
        }
        Some(tables)
    }
}

/// Removes the value at `path`, and the tables that are empty without it. `*` is any key.
fn remove(table: &mut Map<String, Value>, path: &str) {
    let Some((first, rest)) = path.split_once('.') else {
        table.remove(path);
        return;
    };
    table.retain(|key, value| match value {
        Value::Object(inner) if first == "*" || first == key => {
            remove(inner, rest);
            !inner.is_empty()
        }
        _ => true,
    });
}

async fn changes_only_libraries(
    root: &Path,
    since: &str,
    file: &DiffFile,
    name: &Path,
) -> Result<bool> {
    let name = name.file_name().unwrap_or_default().to_string_lossy();
    let Some(manifest) = Manifest::of(&folded(&name)) else {
        return Ok(true);
    };
    let path = root.join(&file.path);
    let new = match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => std::fs::read(&path)?,
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error).with_context(|| format!("Cannot read {}", path.display())),
    };
    let old = if file.is_new {
        Vec::new()
    } else {
        let mut object = std::ffi::OsString::from(format!("{since}:"));
        object.push(&file.path);
        git(root, &["cat-file".as_ref(), "blob".as_ref(), &object]).await?
    };
    let (Ok(old), Ok(new)) = (String::from_utf8(old), String::from_utf8(new)) else {
        return Ok(false);
    };
    let old = manifest.without_libraries(&old);
    Ok(old.is_some() && old == manifest.without_libraries(&new))
}

/// Every link of the worktree, once for each place it leads through and for the place where it
/// ends: `.husky/pre-commit` runs `scripts/hook` when it is a link to it.
async fn links(root: &Path, since: &str, files: &[DiffFile]) -> Result<Vec<(PathBuf, PathBuf)>> {
    let tree = git(
        root,
        &["ls-tree", "-r", "-z", "--full-tree", since].map(AsRef::as_ref),
    )
    .await?;
    let mut links = Vec::new();
    for entry in tree.split(|byte| *byte == 0) {
        if entry.starts_with(b"120000 ")
            && let Some(tab) = entry.iter().position(|byte| *byte == b'\t')
        {
            links.push(PathBuf::try_from_bytes(&entry[tab + 1..])?);
        }
    }
    links.extend(files.iter().map(|file| file.path.clone()));
    Ok(links
        .into_iter()
        .filter(|link| root.join(link).is_symlink())
        .flat_map(|link| {
            steps(root, &link)
                .into_iter()
                .map(move |step| (step, link.clone()))
        })
        .collect())
}

/// The places inside `root` that opening `link` goes through, also when the last one is missing.
fn steps(root: &Path, link: &Path) -> Vec<PathBuf> {
    /// As many as Linux follows.
    const LINK_LIMIT: usize = 40;
    let parts = |path: &Path| {
        let mut parts = path
            .components()
            .map(|part| part.as_os_str().to_os_string())
            .collect::<Vec<_>>();
        parts.reverse();
        parts
    };
    let mut steps = Vec::new();
    let mut here = root.to_path_buf();
    let mut ahead = parts(link);
    while let Some(part) = ahead.pop() {
        if part == Component::ParentDir.as_os_str() {
            here.pop();
            continue;
        }
        if part == Component::CurDir.as_os_str() {
            continue;
        }
        here.push(part);
        if let Ok(target) = std::fs::read_link(&here) {
            if steps.len() == LINK_LIMIT {
                break;
            }
            steps.push(here.clone());
            here.pop();
            ahead.extend(parts(&target));
        }
    }
    steps.push(here);
    steps
        .iter()
        .filter_map(|step| Some(step.strip_prefix(root).ok()?.to_path_buf()))
        .collect()
}

/// Only for commands that read objects. The `.git` file of the worktree says where they are, and
/// an agent may have changed it, so nothing here may start a program: no hook, no filter, no
/// fetch of a missing object.
async fn git(root: &Path, arguments: &[&std::ffi::OsStr]) -> Result<Vec<u8>> {
    let mut command = util::command::new_command("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    for setting in SAFE_CONFIG {
        command.args(["-c", setting]);
    }
    let output = command
        .current_dir(root)
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(arguments)
        .output()
        .await
        .context("Cannot start git")?;
    ensure!(
        output.status.success(),
        "git cannot read the thread's last commit: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

/// `true` for the paths of `SBR-23`: `.env*`, keys, credential files.
pub fn is_secret(path: &PathBuf) -> bool {
    const FOLDERS: &[&str] = &[".aws", ".gnupg", ".ssh"];
    const NAMES: &[&str] = &[
        ".credentials.json",
        ".git-credentials",
        ".htpasswd",
        ".netrc",
        ".npmrc",
        ".pgpass",
        ".pypirc",
        "credentials",
        "credentials.json",
        "credentials.toml",
        "id_dsa",
        "id_ecdsa",
        "id_ecdsa_sk",
        "id_ed25519",
        "id_ed25519_sk",
        "id_rsa",
    ];
    const ENDINGS: &[&str] = &[
        ".jks",
        ".kdbx",
        ".key",
        ".keystore",
        ".p12",
        ".pem",
        ".pfx",
        ".ppk",
    ];
    let names = path
        .components()
        .map(|part| folded(&part.as_os_str().to_string_lossy()))
        .collect::<Vec<_>>();
    let Some(name) = names.last() else {
        return false;
    };
    name.starts_with(".env")
        || NAMES.contains(&name.as_str())
        || ENDINGS.iter().any(|ending| name.ends_with(ending))
        || names.iter().any(|name| FOLDERS.contains(&name.as_str()))
}

/// Reads a command line far enough to find the commands of `PP-10` in it. It never decides that a
/// command is harmless: what it does not understand still goes to the person.
mod shell {
    use std::{
        collections::HashSet,
        path::{Path, PathBuf},
    };

    use super::{folded, real_path};

    const DEPTH_LIMIT: usize = 8;

    /// How many programs to look at in one request.
    const PROGRAM_LIMIT: usize = 1000;

    const SHELLS: &[&str] = &["bash", "dash", "fish", "ksh", "sh", "zsh"];

    /// Words before the command itself.
    const KEYWORDS: &[&str] = &[
        "!", "do", "elif", "else", "if", "then", "until", "while", "{", "}",
    ];

    /// Programs that run the command in their arguments. `find` does too, after `-exec`.
    const WRAPPERS: &[&str] = &[
        "bun x",
        "bundle exec",
        "bunx",
        "busybox",
        "caffeinate",
        "command",
        "doas",
        "env",
        "exec",
        "ionice",
        "nice",
        "nohup",
        "npm exec|x",
        "npx",
        "parallel",
        "pipenv run",
        "pipx run",
        "pnpm dlx|exec",
        "pnpx",
        "poetry run",
        "python",
        "python3",
        "setsid",
        "stdbuf",
        "sudo",
        "time",
        "timeout",
        "uv run",
        "uvx",
        "xargs",
        "yarn dlx|exec",
    ];

    /// Pushing, publishing, writing to other people and changing a branch or another ref.
    /// `read_git` adds the git commands that only sometimes do.
    const OUTWARD: &[&str] = &[
        "bun publish",
        "cargo owner|publish|yank",
        "docker push",
        "dotnet nuget push",
        "firebase deploy",
        "flit publish",
        "fly|flyctl deploy",
        "gem push|yank",
        "gh gist create|delete|edit",
        "gh issue close|comment|create|delete|edit|reopen",
        "gh pr close|comment|create|edit|merge|ready|reopen|review",
        "gh release create|delete|edit|upload",
        "gh repo archive|create|delete|edit|rename|sync",
        "gh workflow run",
        "git am|cherry-pick|commit|fast-import|filter-branch|filter-repo|merge|pull|push|rebase",
        "git http-push|reset|revert|send-email|send-pack|update-ref",
        "git lfs|subtree push",
        "git svn dcommit",
        "glab mr create|merge",
        "hatch publish",
        "helm push",
        "mvn deploy",
        "netlify deploy",
        "npm|pnpm access|deprecate|dist-tag|owner|publish|unpublish",
        "ovsx publish",
        "pod trunk push",
        "podman push",
        "poetry publish",
        "twine upload",
        "uv publish",
        "vercel deploy",
        "vsce publish",
        "wrangler deploy|publish",
        "yarn npm publish",
        "yarn publish",
    ];

    const MAILERS: &[&str] = &[
        "mail", "mailx", "msmtp", "mutt", "neomutt", "sendmail", "ssmtp", "swaks",
    ];

    pub struct Reading {
        /// One of the commands of `PP-10` is in there.
        pub forbidden: bool,
        pub understood: bool,
        commands: usize,
    }

    impl Reading {
        /// One command, with nothing left to guess.
        pub fn is_simple(&self) -> bool {
            self.understood && self.commands == 1
        }
    }

    pub fn read(command: &str, argv: Option<&[String]>, cwd: &Path, roots: &[&Path]) -> Reading {
        let mut reader = Reader {
            reading: Reading {
                forbidden: false,
                understood: true,
                commands: 0,
            },
            cwd: Some(cwd.to_path_buf()),
            roots,
            depth: 0,
            programs: 0,
        };
        match argv {
            Some(argv) => {
                let words = argv.iter().map(|text| Word {
                    text: text.clone(),
                    is_known: true,
                });
                reader.command(&words.collect::<Vec<_>>());
            }
            None => reader.script(command),
        }
        reader.reading
    }

    struct Word {
        text: String,
        /// `false` when the shell would put something else in its place.
        is_known: bool,
    }

    #[derive(Default)]
    struct Line {
        words: Vec<Word>,
        word: Option<Word>,
        /// The next word is the file of a `>` or `<`.
        is_target: bool,
    }

    impl Line {
        fn end_word(&mut self) {
            if let Some(word) = self.word.take()
                && !std::mem::take(&mut self.is_target)
            {
                self.words.push(word);
            }
        }

        fn take(&mut self) -> Vec<Word> {
            self.end_word();
            std::mem::take(self).words
        }
    }

    struct Reader<'a> {
        reading: Reading,
        /// `None` once a `cd` led somewhere unknown.
        cwd: Option<PathBuf>,
        roots: &'a [&'a Path],
        depth: usize,
        programs: usize,
    }

    /// Where a program could start in the words of a command.
    struct Place<'a> {
        words: &'a [Word],
        /// `false` when this can also be the value of the option before it.
        is_certain: bool,
    }

    type Characters<'a> = std::iter::Peekable<std::str::Chars<'a>>;

    impl Reader<'_> {
        fn script(&mut self, text: &str) {
            let characters = &mut text.chars().peekable();
            while self.nest(characters) {
                // A bracket that nothing opened, as in `case`.
                self.reading.understood = false;
            }
        }

        /// A `$(…)`, `(…)` or `<(…)`, after its opening bracket. What it does to the folder ends
        /// with it.
        fn group(&mut self, characters: &mut Characters<'_>) {
            let cwd = self.cwd.clone();
            self.reading.understood &= self.nest(characters);
            self.cwd = cwd;
        }

        fn nest(&mut self, characters: &mut Characters<'_>) -> bool {
            if self.depth == DEPTH_LIMIT {
                self.give_up(characters);
                return false;
            }
            self.depth += 1;
            let is_closed = self.list(characters);
            self.depth -= 1;
            is_closed
        }

        fn give_up(&mut self, characters: &mut Characters<'_>) {
            self.reading.understood = false;
            characters.for_each(drop);
        }

        /// Commands up to a closing bracket, or up to the end, which gives `false`.
        fn list(&mut self, characters: &mut Characters<'_>) -> bool {
            let mut line = Line::default();
            let mut is_closed = false;
            while let Some(character) = characters.next() {
                match character {
                    ' ' | '\t' | '\r' => line.end_word(),
                    '#' if line.word.is_none() => {
                        while characters.next_if(|next| *next != '\n').is_some() {}
                    }
                    '&' if characters.peek() == Some(&'>') => line.end_word(),
                    '\n' | ';' | '&' | '|' => self.command(&line.take()),
                    '(' => {
                        self.command(&line.take());
                        self.group(characters);
                    }
                    ')' => {
                        is_closed = true;
                        break;
                    }
                    '<' | '>' => {
                        // The number in `2>` is not an argument.
                        line.word.take_if(|word| word.text.parse::<u32>().is_ok());
                        line.end_word();
                        if characters.next_if_eq(&'(').is_some() {
                            self.group(characters);
                            continue;
                        }
                        let mut arrow = String::from(character);
                        while let Some(next) =
                            characters.next_if(|next| matches!(next, '<' | '>' | '&' | '|'))
                        {
                            arrow.push(next);
                        }
                        if arrow == "<<" {
                            // Text follows, and nothing here looks for the word that ends it.
                            self.give_up(characters);
                        }
                        line.is_target = true;
                    }
                    _ => {
                        let word = line.word.get_or_insert_with(|| Word {
                            text: String::new(),
                            is_known: true,
                        });
                        self.in_word(character, characters, word);
                    }
                }
            }
            self.command(&line.take());
            is_closed
        }

        fn in_word(&mut self, character: char, characters: &mut Characters<'_>, word: &mut Word) {
            match character {
                '\'' => loop {
                    match characters.next() {
                        Some('\'') => break,
                        Some(character) => word.text.push(character),
                        None => {
                            self.reading.understood = false;
                            break;
                        }
                    }
                },
                '"' => loop {
                    match characters.next() {
                        Some('"') => break,
                        Some('\\') => match characters.next() {
                            Some('\n') => {}
                            Some(next) => {
                                if !matches!(next, '$' | '`' | '"' | '\\') {
                                    word.text.push('\\');
                                }
                                word.text.push(next);
                            }
                            None => self.reading.understood = false,
                        },
                        Some(character @ ('$' | '`')) => {
                            self.expansion(character, characters, word);
                        }
                        Some(character) => word.text.push(character),
                        None => {
                            self.reading.understood = false;
                            break;
                        }
                    }
                },
                '\\' => match characters.next() {
                    Some('\n') => {}
                    Some(next) => word.text.push(next),
                    None => self.reading.understood = false,
                },
                '$' | '`' => self.expansion(character, characters, word),
                '{' if characters
                    .peek()
                    .is_some_and(|next| !next.is_whitespace() && *next != '}') =>
                {
                    word.is_known = false;
                    word.text.push('{');
                }
                _ => word.text.push(character),
            }
        }

        fn expansion(&mut self, character: char, characters: &mut Characters<'_>, word: &mut Word) {
            word.is_known = false;
            if character == '`' {
                let mut script = String::new();
                loop {
                    match characters.next() {
                        Some('`') => break,
                        Some('\\') => script.extend(characters.next()),
                        Some(character) => script.push(character),
                        None => {
                            self.reading.understood = false;
                            break;
                        }
                    }
                }
                let cwd = self.cwd.clone();
                self.script(&script);
                self.cwd = cwd;
            } else if characters.next_if_eq(&'(').is_some() {
                self.group(characters);
            } else {
                word.text.push('$');
            }
        }

        fn command(&mut self, mut words: &[Word]) {
            while let [first, rest @ ..] = words
                && (is_assignment(&first.text) || KEYWORDS.contains(&first.text.as_str()))
            {
                words = rest;
            }
            if words.is_empty() {
                return;
            }
            self.reading.commands += 1;
            let mut places = vec![Place {
                words,
                is_certain: true,
            }];
            let mut seen = HashSet::new();
            while let Some(place) = places.pop() {
                if !seen.insert((place.words.len(), place.is_certain)) {
                    continue;
                }
                if self.programs == PROGRAM_LIMIT {
                    self.reading.understood = false;
                    return;
                }
                self.programs += 1;
                self.program(&place);
                self.wrapped(place.words, &mut places);
            }
        }

        /// The commands in the arguments of a program that runs them.
        fn wrapped<'a>(&mut self, words: &'a [Word], places: &mut Vec<Place<'a>>) {
            let Some((first, arguments)) = words.split_first() else {
                return;
            };
            if program_name(first) == "find" {
                let commands = arguments.iter().enumerate().filter(|(_, word)| {
                    matches!(word.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                });
                places.extend(commands.map(|(index, _)| Place {
                    words: &arguments[index + 1..],
                    is_certain: true,
                }));
                return;
            }
            let arguments = after_any(WRAPPERS, words).unwrap_or_default();
            // What `python -c` takes is not for a shell.
            let takes_lines = !program_name(first).starts_with("python");
            let mut may_be_value = false;
            for (index, word) in arguments.iter().enumerate() {
                let text = word.text.as_str();
                // `env -S 'a b'` and `npx --call='a b'` take a whole command line in one word.
                let line = if let Some(line) = text.strip_prefix("-S") {
                    line
                } else if text.starts_with('-') {
                    text.split_once('=').map_or("", |(_, value)| value)
                } else {
                    text
                };
                if takes_lines && line.contains(char::is_whitespace) && !is_assignment(text) {
                    self.nested(line, word.is_known);
                } else if text.starts_with('-') {
                    may_be_value = text != "--" && !text.contains('=');
                    continue;
                } else if !word.is_known {
                    self.reading.understood = false;
                    continue;
                } else if is_assignment(text)
                    || text.starts_with(|first: char| first.is_ascii_digit())
                {
                    // A variable for `env`, or the time for `timeout`.
                    may_be_value = false;
                    continue;
                } else {
                    places.push(Place {
                        words: &arguments[index..],
                        is_certain: !may_be_value,
                    });
                }
                if !std::mem::take(&mut may_be_value) {
                    break;
                }
            }
        }

        fn program(&mut self, place: &Place<'_>) {
            let [first, arguments @ ..] = place.words else {
                return;
            };
            self.reading.understood &= first.is_known;
            let name = program_name(first);
            // A folder can have this name too, so the word alone says little.
            let is_mailer = MAILERS.contains(&name.as_str())
                && (first.text.starts_with('/') || !first.text.contains('/'));
            self.reading.understood &= !is_mailer || place.is_certain;
            let is_dangerous = is_mailer && place.is_certain
                || after_any(OUTWARD, place.words).is_some()
                || match name.as_str() {
                    "git" => changes_a_ref(arguments),
                    "find" => self.find_deletes_outside(arguments),
                    "rm" | "rmdir" | "unlink" | "shred" | "trash" | "mv" => {
                        self.any_outside(arguments)
                    }
                    _ => false,
                };
            self.reading.forbidden |= is_dangerous;
            match name.as_str() {
                "cd" | "pushd" => {
                    self.cwd = match arguments {
                        [folder] if folder.is_known && !folder.text.starts_with(['-', '~']) => self
                            .cwd
                            .as_ref()
                            .and_then(|cwd| real_path(&cwd.join(&folder.text))),
                        _ => None,
                    };
                }
                "eval" => {
                    let script = arguments
                        .iter()
                        .map(|word| word.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    self.nested(&script, arguments.iter().all(|word| word.is_known));
                }
                name if SHELLS.contains(&name) => {
                    let option = arguments.iter().position(|word| {
                        word.text.starts_with('-')
                            && !word.text.starts_with("--")
                            && word.text.contains('c')
                    });
                    let script = option.and_then(|option| {
                        arguments[option + 1..]
                            .iter()
                            .find(|word| !word.text.starts_with(['-', '+']))
                    });
                    match script {
                        Some(script) => self.nested(&script.text, script.is_known),
                        // It runs a file, or what it reads.
                        None => self.reading.understood = false,
                    }
                }
                _ => {}
            }
        }

        /// The shell that runs `script` is not a command of its own.
        fn nested(&mut self, script: &str, is_known: bool) {
            self.reading.understood &= is_known;
            self.reading.commands = self.reading.commands.saturating_sub(1);
            self.script(script);
        }

        fn find_deletes_outside(&mut self, arguments: &[Word]) -> bool {
            let deletes = arguments
                .iter()
                .any(|word| word.text == "-delete" || program_name(word) == "rm");
            // How to follow links comes before the folders, and the conditions after them.
            let is_early = |word: &&Word| {
                matches!(word.text.as_str(), "-H" | "-L" | "-P") || word.text.starts_with("-O")
            };
            let start = arguments.iter().take_while(is_early).count();
            let folders = arguments[start..]
                .iter()
                .take_while(|word| !word.text.starts_with(['-', '(', '!']))
                .count();
            deletes && self.any_outside(&arguments[start..start + folders])
        }

        /// Whether one of the paths leads out of the folders of this run, or into `.git`.
        fn any_outside(&mut self, arguments: &[Word]) -> bool {
            let mut only_paths = false;
            let mut found = false;
            for word in arguments {
                if !only_paths && word.text.starts_with('-') {
                    only_paths = word.text == "--";
                    continue;
                }
                if word.text.starts_with('~') {
                    found = true;
                    continue;
                }
                let path = self
                    .cwd
                    .as_ref()
                    .filter(|_| word.is_known)
                    .and_then(|cwd| real_entry(&cwd.join(&word.text)));
                match path {
                    Some(path) => {
                        found |= !self.roots.iter().any(|root| path.starts_with(root))
                            || path
                                .iter()
                                .any(|part| folded(&part.to_string_lossy()) == ".git");
                    }
                    None => self.reading.understood = false,
                }
            }
            found
        }
    }

    /// Like `real_path`, but a link at the end stays: deleting it leaves its target alone.
    fn real_entry(path: &Path) -> Option<PathBuf> {
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => Some(real_path(parent)?.join(name)),
            _ => real_path(path),
        }
    }

    fn is_assignment(text: &str) -> bool {
        text.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty()
                && !name.starts_with(|first: char| first.is_ascii_digit())
                && name
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
        })
    }

    fn program_name(word: &Word) -> String {
        folded(word.text.rsplit('/').next().unwrap_or_default())
    }

    /// What follows the first rule that `words` start with. A rule is the program and its
    /// subcommands, with `|` between alternatives.
    fn after_any<'a>(rules: &[&str], words: &'a [Word]) -> Option<&'a [Word]> {
        let (first, arguments) = words.split_first()?;
        let program = program_name(first);
        rules.iter().find_map(|rule| {
            let mut parts = rule.split(' ');
            let is_program = parts.next()?.split('|').any(|name| name == program);
            is_program.then(|| after_subcommands(parts, arguments))?
        })
    }

    fn after_subcommands<'a, 'b>(
        mut parts: impl Iterator<Item = &'b str> + Clone,
        arguments: &'a [Word],
    ) -> Option<&'a [Word]> {
        let Some(names) = parts.next() else {
            return Some(arguments);
        };
        subcommands(arguments)
            .into_iter()
            .filter(|(found, _)| names.split('|').any(|name| name == *found))
            .find_map(|(_, rest)| after_subcommands(parts.clone(), rest))
    }

    /// The word that can be the subcommand, with what follows it. After an option there are two:
    /// `-C` in `git -C folder push` takes a value and `--locked` in `cargo --locked publish` does
    /// not.
    fn subcommands(arguments: &[Word]) -> Vec<(&str, &[Word])> {
        let mut found = Vec::new();
        let mut may_be_value = false;
        for (index, word) in arguments.iter().enumerate() {
            // `+nightly` picks a toolchain.
            if word.text.starts_with(['-', '+']) {
                may_be_value = word.text.starts_with('-') && !word.text.contains('=');
                continue;
            }
            found.push((word.text.as_str(), &arguments[index + 1..]));
            if !std::mem::take(&mut may_be_value) {
                break;
            }
        }
        found
    }

    /// The git commands that change a ref in some of their forms and only read in others.
    fn changes_a_ref(arguments: &[Word]) -> bool {
        subcommands(arguments).into_iter().any(|(name, rest)| {
            let has = |options: &[&str]| {
                rest.iter()
                    .any(|word| options.contains(&word.text.as_str()))
            };
            // Short options may be joined with each other and with their value.
            let has_letter = |letters: &[char]| {
                rest.iter().any(|word| {
                    word.text
                        .strip_prefix('-')
                        .is_some_and(|text| !text.starts_with('-') && text.contains(letters))
                })
            };
            let names = rest
                .iter()
                .map(|word| word.text.as_str())
                .filter(|text| !text.starts_with('-'))
                .collect::<Vec<_>>();
            match name {
                "branch" | "tag" => {
                    has_letter(&['C', 'D', 'M', 'c', 'd', 'f', 'm', 'u'])
                        || has(&[
                            "--copy",
                            "--delete",
                            "--force",
                            "--move",
                            "--unset-upstream",
                        ])
                        || !names.is_empty()
                            && !has(&[
                                "-l",
                                "-n",
                                "-v",
                                "--contains",
                                "--format",
                                "--list",
                                "--merged",
                                "--no-contains",
                                "--no-merged",
                                "--points-at",
                                "--sort",
                                "--verify",
                            ])
                }
                "checkout" => has_letter(&['B', 'b']) || has(&["--orphan"]),
                "fetch" => names.iter().skip(1).any(|name| name.contains(':')),
                "stash" => !matches!(names.first(), Some(&("list" | "show"))),
                "switch" => {
                    has_letter(&['C', 'c']) || has(&["--create", "--force-create", "--orphan"])
                }
                "symbolic-ref" => names.len() > 1 || has(&["-d", "--delete"]),
                "worktree" => names.first() != Some(&"list"),
                _ => false,
            }
        })
    }
}
