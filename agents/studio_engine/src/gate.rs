//! `StudioGate`: the permission gate of one agent run (ADR-24).

use std::{
    collections::{BTreeSet, HashSet},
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

/// Never empty. `roots` are the folders where the agent may delete files, the worktree first.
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
                forbidden: reading.is_outward || (reading.is_unclear && !request.contained),
                wants_out: !request.contained || !reading.is_single,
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
    // `Some(None)` when it is not there, `None` when it is not a text.
    let text = |field: &str| match input.get(field) {
        None | Some(Value::Null) => Some(None),
        Some(value) => value.as_str().map(Some),
    };
    let mut asked = PathBuf::from(match tool {
        "Read" => text("file_path")??,
        _ => text("path")?.unwrap_or("."),
    });
    let mut secret = false;
    if tool == "Glob" {
        // The part before the first wildcard is a folder, and it may lead anywhere.
        let mut parts = Path::new(text("pattern")??).components();
        asked.extend(parts.by_ref().take_while(|part| {
            !part
                .as_os_str()
                .to_string_lossy()
                .contains(['*', '?', '[', '{'])
        }));
        if parts.any(|part| part.as_os_str() == "..") {
            return None;
        }
    } else if tool == "Grep" {
        text("pattern")??;
        let globs = text("glob")?.unwrap_or_default();
        secret = globs.split_whitespace().any(may_name_a_secret);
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

/// A glob makes a search open files that it skips otherwise, such as `.env`. The CLI keeps those
/// closed; this only lets through what cannot mean them: `total.ts`, `src/**/*Total*.{ts,tsx}`.
/// Working out what any other pattern matches would take the CLI's own matcher.
fn may_name_a_secret(glob: &str) -> bool {
    /// What usually follows `.env`.
    const ENV_ENDINGS: &[&str] = &[
        "backup",
        "ci",
        "dev",
        "development",
        "docker",
        "local",
        "preview",
        "prod",
        "production",
        "staging",
        "test",
    ];
    if glob.starts_with('!') {
        return false;
    }
    let is_plain = |text: &str, others: &str| {
        text.chars()
            .all(|character| character.is_alphanumeric() || others.contains(character))
    };
    let (folders, name) = glob.rsplit_once('/').unwrap_or(("", glob));
    let (start, rest) = name.split_once('{').unwrap_or((name, "}"));
    let Some((alternatives, end)) = rest.split_once('}') else {
        return true;
    };
    !is_plain(folders, "-_.*/{,}")
        || folders
            .split(['/', '{', ',', '}'])
            .any(|name| is_secret(&name.into()))
        || alternatives.split(',').any(|alternative| {
            let name = folded(&format!("{start}{alternative}{end}"));
            let ending = name.rsplit_once('*').map(|(_, ending)| ending);
            !is_plain(&name, "-_.*")
                || name.starts_with('.')
                || is_secret(&name.replace('*', "").into())
                || ending.is_some_and(|ending| {
                    ending
                        .strip_prefix('.')
                        .and_then(|ending| ending.rsplit('.').next())
                        .is_none_or(|last| last.is_empty() || ENV_ENDINGS.contains(&last))
                        || is_secret(&ending.into())
                })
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
            .map(|action| match policy::decide(action, &self.territory) {
                // The person typed this one in the settings of the project.
                Verdict::Deny(..) if is_unclear(request, &roots) && self.is_typed(request) => {
                    Verdict::Ask(PolicyLine::Pp08)
                }
                Verdict::Deny(line, _) if is_unclear(request, &roots) => {
                    Verdict::Deny(line, UNCLEAR.into())
                }
                verdict => verdict,
            })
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

    fn is_typed(&self, request: &PermissionRequest) -> bool {
        match &request.kind {
            // With `argv` it can be another command that runs.
            PermissionKind::Exec { command, argv } => {
                argv.is_none() && self.is_listed(command, &request.cwd)
            }
            _ => false,
        }
    }

    fn is_listed(&self, command: &String, cwd: &Path) -> bool {
        self.approved_commands.contains(command)
            && real_path(cwd).as_ref() == Some(&self.territory.worktree)
    }

    fn is_approved(&self, request: &PermissionRequest, roots: &[&Path]) -> bool {
        matches!(&request.kind, PermissionKind::Exec { command, argv } if {
            self.is_listed(command, &request.cwd)
                && shell::read(command, argv.as_deref(), &request.cwd, roots).is_single
        })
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

/// Tells the agent how to ask, because it has only a few refusals (`E-21`).
const UNCLEAR: &str = "Moon only lets you ask for plain commands outside the sandbox, one at a time: \
    a program and its arguments, with no variables, wildcards, substitution, redirection to a file, \
    `sh -c`, `env` or `sudo`, and no place outside the thread's folder. `cd` can only come first, and `cp` or `mv` only last. \
    Ask for `git` in the thread's folder itself, without `cd` or a variable before it.";

fn is_unclear(request: &PermissionRequest, roots: &[&Path]) -> bool {
    matches!(&request.kind, PermissionKind::Exec { command, argv } if {
        let reading = shell::read(command, argv.as_deref(), &request.cwd, roots);
        reading.is_unclear && !reading.is_outward
    })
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
    ".buildkite",
    ".circleci",
    ".lefthook.json",
    ".lefthook.toml",
    ".lefthook.yaml",
    ".lefthook.yml",
    ".npmrc",
    ".pnpmfile.cjs",
    ".simple-git-hooks.js",
    ".simple-git-hooks.json",
    ".travis.yml",
    ".yarnrc.yml",
    "azure-pipelines.yml",
    "binding.gyp",
    "bitbucket-pipelines.yml",
    "build.gradle",
    "build.gradle.kts",
    "cmakelists.txt",
    "gemfile",
    "gradlew",
    "gradlew.bat",
    "jenkinsfile",
    "lefthook.json",
    "lefthook.toml",
    "mvnw",
    "package.swift",
    "pnpm-workspace.yaml",
    "podfile",
    "pom.xml",
    "project.pbxproj",
    "rakefile",
    "settings.gradle",
    "settings.gradle.kts",
    "setup.py",
    "simple-git-hooks.json",
    "taskfile.yaml",
    "taskfile.yml",
];

const AGENT_SETTINGS: &[&str] = &[
    ".agents",
    ".cursor",
    ".cursorrules",
    ".gemini",
    ".windsurfrules",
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
    let tracked = tracked(&root, since, files).await?;
    let links = links(&root, &tracked);
    let scripts = scripts(&root, &tracked);
    let mut changed = Vec::new();
    for file in files {
        let mut kind = ChangedFileKind::Ordinary;
        // One file can have several names, and tools may know it by any of them.
        let Some(names) = names(&file.path, &links) else {
            changed.push(ChangedFile {
                path: file.path.clone(),
                kind: ChangedFileKind::RunsSomewhere,
            });
            continue;
        };
        for name in names {
            let mut other = kind_of(&root, since, file, &name).await?;
            if other == ChangedFileKind::Ordinary
                && scripts.contains(&folded_path(&name))
                && !agent_evidence::is_test_file(&name)
            {
                other = ChangedFileKind::RunsSomewhere;
            }
            if weight(other) > weight(kind) {
                kind = other;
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

/// The symlinks and the `package.json` files of the worktree, from the last commit and from the
/// changes since.
async fn tracked(root: &Path, since: &str, files: &[DiffFile]) -> Result<BTreeSet<PathBuf>> {
    let tree = git(
        root,
        &["ls-tree", "-r", "-z", "--full-tree", since].map(AsRef::as_ref),
    )
    .await?;
    let mut tracked = BTreeSet::from_iter(files.iter().map(|file| file.path.clone()));
    for entry in tree.split(|byte| *byte == 0) {
        if let Some(tab) = entry.iter().position(|byte| *byte == b'\t')
            && (entry.starts_with(b"120000 ") || entry.ends_with(b"package.json"))
        {
            tracked.insert(PathBuf::try_from_bytes(&entry[tab + 1..])?);
        }
    }
    Ok(tracked)
}

/// Every link, once for each place it leads through and for the place where it ends:
/// `.husky/pre-commit` runs `scripts/hook` when it is a link to it.
fn links(root: &Path, tracked: &BTreeSet<PathBuf>) -> Vec<(PathBuf, PathBuf)> {
    tracked
        .iter()
        .filter(|link| root.join(link).is_symlink())
        .flat_map(|link| {
            steps(root, link)
                .into_iter()
                .map(move |step| (step, link.clone()))
        })
        .collect()
}

/// Every name that leads to `path`, also through several links one after another. `None` when
/// there are too many to look at.
fn names(path: &Path, links: &[(PathBuf, PathBuf)]) -> Option<Vec<PathBuf>> {
    const NAME_LIMIT: usize = 1000;
    let mut found = vec![(path.to_path_buf(), Vec::new())];
    let mut next = 0;
    while let Some((name, used)) = found.get(next).cloned() {
        next += 1;
        for (step, link) in links {
            // Links that lead into each other would give names without end.
            if let Ok(rest) = name.strip_prefix(step)
                && !used.contains(&link)
            {
                let other = link.iter().chain(rest).collect::<PathBuf>();
                if !found.iter().any(|(name, _)| *name == other) {
                    found.push((other, [used.as_slice(), &[link]].concat()));
                }
            }
        }
        if found.len() > NAME_LIMIT {
            return None;
        }
    }
    Some(found.into_iter().map(|(name, _)| name).collect())
}

/// The files that the `scripts` of a `package.json` run, also under the shorter names that Node
/// takes. What such a file loads in turn is not followed. The app itself is not a script.
fn scripts(root: &Path, tracked: &BTreeSet<PathBuf>) -> HashSet<PathBuf> {
    const STARTS_THE_APP: &[&str] = &["dev", "preview", "serve", "start"];
    const INTERPRETERS: &[&str] = &[
        ".",
        "babel-node",
        "bash",
        "bun",
        "dash",
        "deno",
        "esno",
        "jiti",
        "ksh",
        "node",
        "nodemon",
        "perl",
        "php",
        "pwsh",
        "python",
        "ruby",
        "sh",
        "source",
        "ts-node",
        "tsx",
        "vite-node",
        "zsh",
        "zx",
    ];
    let mut found = HashSet::new();
    for manifest in tracked.iter().filter(|path| path.ends_with("package.json")) {
        let place = root.join(manifest);
        let text = place
            .canonicalize()
            .ok()
            .filter(|real| real.starts_with(root))
            .and_then(|real| std::fs::read_to_string(real).ok())
            .unwrap_or_default();
        // One that cannot be read is `RunsSomewhere` itself as soon as it changes.
        let package = serde_json::from_str::<Value>(&text).unwrap_or_default();
        let scripts = package.get("scripts").and_then(Value::as_object);
        for (_, script) in scripts
            .into_iter()
            .flatten()
            .filter(|(name, _)| !STARTS_THE_APP.contains(&name.as_str()))
        {
            for command in script
                .as_str()
                .unwrap_or_default()
                .split(['&', '|', ';', '(', ')', '\n'])
            {
                let words = command
                    .split_whitespace()
                    .map(|word| word.trim_matches(['"', '\'', '`']))
                    .filter(|word| !shell::is_assignment(word))
                    .collect::<Vec<_>>();
                let runs_a_file = words
                    .iter()
                    .any(|word| INTERPRETERS.contains(&shell::program_name(word).as_str()));
                let count = if runs_a_file { words.len() } else { 1 };
                // `--import=./setup.js` names a file too.
                for word in words
                    .into_iter()
                    .take(count)
                    .flat_map(|word| word.split('='))
                {
                    let mut path = manifest.parent().map(Path::to_path_buf).unwrap_or_default();
                    for part in Path::new(word).components() {
                        match part {
                            Component::Normal(name) => path.push(name),
                            Component::ParentDir => drop(path.pop()),
                            _ => {}
                        }
                    }
                    for ending in [
                        "",
                        ".js",
                        ".cjs",
                        ".mjs",
                        ".ts",
                        ".cts",
                        ".mts",
                        ".tsx",
                        "/index.js",
                        "/index.ts",
                    ] {
                        let path = format!("{}{ending}", path.display());
                        found.insert(folded_path(path.as_ref()));
                    }
                }
            }
        }
    }
    found
}

fn folded_path(path: &Path) -> PathBuf {
    folded(&path.to_string_lossy()).into()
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

/// Reads the one kind of command line that has a single meaning: a program and its arguments, or
/// several of those in a row. Everything else is unclear, and nobody is asked about what is
/// unclear: a person could not judge it either. The sandbox keeps commands inside the worktree and
/// off the network; this is only about the ones that ask to leave it.
mod shell {
    use std::path::{Component, Path, PathBuf};

    use super::{folded, real_path};

    /// Words that only a shell understands, what changes how it finds a program or a folder, and
    /// programs that run what is in their arguments.
    const NOT_PLAIN: &[&str] = &[
        "! - . [[ alias autoload bind bindkey builtin busybox caffeinate case chdir",
        "chroot command compgen complete coproc declare disable do doas done elif else",
        "emulate enable end env esac eval exec export fc fi float flock for foreach",
        "function functions getln getopts hash if integer ionice jobs let local mapfile",
        "nice nocorrect noglob nohup osascript parallel popd private read readarray",
        "readonly repeat sandbox-exec sched script select set setopt setsid shopt",
        "source stdbuf strace su sudo taskset then time timeout toybox trap typeset",
        "unalias unfunction unhash unset unsetopt until vared watch while xargs",
        "zcompile zformat zle zmodload zparseopts zregexparse zstyle",
    ];

    /// Setting one of these changes which program a name stands for, or is itself a command.
    const SHELL_SETTINGS: &[&str] = &[
        "argv0",
        "cdpath",
        "fpath",
        "module_path",
        "nullcmd",
        "path",
        "stty",
    ];

    /// More words than anybody reads.
    const WORD_LIMIT: usize = 5_000;

    const SHELLS: &[&str] = &[
        "ash", "bash", "csh", "dash", "fish", "ksh", "mksh", "pwsh", "rbash", "sh", "tcsh", "zsh",
    ];

    /// The shell works out some arguments of these as a sum, and a sum can hold a command.
    const COUNTING: &[&str] = &[
        "[", "break", "bye", "continue", "exit", "kill", "limit", "logout", "print", "printf",
        "return", "shift", "test", "ulimit", "umask", "wait",
    ];

    /// Programs of a project's packages. The program they start is one of their arguments.
    const RUNNERS: &[&str] = &[
        "arch",
        "bun x",
        "bundle exec",
        "bunx",
        "corepack",
        "dotenv",
        "mise exec|x",
        "npm exec|explore|x",
        "npx",
        "pdm run",
        "pipenv run",
        "pipx run",
        "pnpm dlx|exec",
        "pnpx",
        "poetry run",
        "python",
        "uv run",
        "uvx",
        "xcrun",
        "yarn dlx|exec",
    ];

    /// These can bring a link to where a path of the same line leads, after the path was looked at.
    const MOVERS: &str = " bsdtar cp cpio ditto install link ln mv patch pax rsync tar unzip ";

    /// Pushing, publishing and writing to other people.
    const OUTWARD: &[&str] = &[
        "bun|deno publish",
        "cargo owner|publish|yank",
        "changeset publish",
        "docker|podman compose|image|manifest push",
        "docker|podman push",
        "dotnet nuget push",
        "firebase deploy",
        "flit publish",
        "fly|flyctl deploy",
        "gem push|yank",
        "gh gist create|delete|edit",
        "gh issue close|comment|create|delete|edit|lock|new|reopen|transfer",
        "gh pr close|comment|create|edit|lock|merge|new|ready|reopen|review|update-branch",
        "gh release create|delete|edit|new|upload",
        "gh repo archive|create|delete|edit|new|rename|sync",
        "gh workflow run",
        "glab mr create|merge",
        "hatch publish",
        "helm push",
        "lerna publish",
        "mvn deploy",
        "netlify deploy",
        "npm|pnpm access|author|deprecate|dist-tags|owner|pu|publish|unpublish",
        "ovsx publish",
        "pod trunk push",
        "poetry publish",
        "twine|-mtwine upload",
        "uv publish",
        "vercel deploy",
        "vsce publish",
        "wrangler deploy|publish",
        "wrangler pages|versions deploy|publish",
        "yarn npm publish",
        "yarn publish",
    ];

    /// Programs that do nothing but send mail or move money.
    const ONLY_OUTWARD: &[&str] = &[
        "mail", "mailx", "msmtp", "mutt", "neomutt", "sendmail", "ssmtp", "stripe", "swaks",
    ];

    /// The git commands that change nothing. Moon does the rest itself, and the person pushes.
    const GIT_READS: &[&str] = &[
        "git blame|describe|diff|fetch|grep|log|ls-files|ls-remote|ls-tree|merge-base",
        "git branch --contains|--list|--merged|--no-merged|--show-current",
        "git rev-list|rev-parse|shortlog|show|status",
        "git stash|worktree list",
        "git tag --list|-l",
    ];

    #[derive(Default)]
    pub struct Reading {
        /// One of the commands of `PP-10` is in there.
        pub is_outward: bool,
        /// Nobody can say what it does, or it names a place outside the folders of the run.
        pub is_unclear: bool,
        /// One command, and nothing else on the line.
        pub is_single: bool,
    }

    pub fn read(command: &str, argv: Option<&[String]>, cwd: &Path, roots: &[&Path]) -> Reading {
        let line = read_line(command)
            // What runs is `argv`, and the person is shown `command`.
            .filter(|line| argv.is_none_or(|argv| line.commands == [argv]))
            .and_then(|line| match line.commands.as_slice() {
                [words] if line.is_single => match script_of(words) {
                    Some(script) => read_line(script),
                    None => Some(line),
                },
                _ => Some(line),
            });
        let Some(line) = line else {
            return Reading {
                is_unclear: true,
                ..Reading::default()
            };
        };
        let mut reading = Reading {
            is_single: line.is_single,
            ..Reading::default()
        };
        let mut folders = vec![cwd.to_path_buf()];
        reading.is_unclear |= leads_out(".", &folders, roots);
        // In another folder, or with another home, git reads settings that name programs.
        let mut is_elsewhere = real_path(cwd).as_deref() != roots.first().copied();
        for (index, words) in line.commands.iter().enumerate() {
            let start = words.iter().take_while(|word| is_assignment(word)).count();
            reading.is_single &= start == 0;
            let command = &words[start..];
            is_elsewhere |= start > 0;
            let started = after_any(RUNNERS, command).and_then(|rest| subcommands(rest).last());
            let is_git = command
                .first()
                .map(String::as_str)
                .into_iter()
                .chain(started.map(|(program, _)| program))
                .any(|program| program_name(program) == "git");
            reading.is_unclear |= is_git && is_elsewhere;
            let moves = command.first().is_some_and(|program| {
                let name = program_name(program);
                let name = name.strip_prefix('g').unwrap_or(&name);
                MOVERS.contains(&format!(" {name} "))
            });
            let is_last = index + 1 == line.commands.len();
            reading.is_unclear |= moves && (!is_last || line.overlaps);
            // `GIT_DIR=a git status` is `git --git-dir=a status`.
            reading.is_outward |= is_outward(command)
                || is_git && words[..start].iter().any(|word| word.starts_with("GIT_"));
            // Tools of the system lie elsewhere, and are named by their full path. A link to one,
            // such as `.venv/bin/python`, counts for the place where it lies.
            let is_in_reach = |program: &String| {
                program.starts_with('/')
                    || program
                        .rsplit_once('/')
                        .is_none_or(|(folder, _)| !leads_out(folder, &folders, roots))
            };
            // In these zsh puts the path of `program` for `=program`.
            let is_more_than_text = |word: &String| {
                let name = folded(word.split(['=', '+']).next().unwrap_or_default());
                SHELL_SETTINGS.contains(&name.as_str())
                    || word.contains("==")
                    || word.contains(":=")
                    || word.contains(['$', '`'])
            };
            reading.is_unclear |= !is_plain(command)
                || !command.first().is_none_or(is_in_reach)
                || words[..start].iter().any(is_more_than_text)
                || command
                    .iter()
                    .skip(1)
                    .chain(&words[..start])
                    .any(|word| leads_out(word, &folders, roots));
            if let [program, folder, ..] = command
                && matches!(program.as_str(), "cd" | "pushd")
            {
                // A shell takes `link/..` for the place of the link, and a program for the place
                // above its target.
                let goes_back = Path::new(folder)
                    .components()
                    .skip_while(|part| matches!(part, Component::ParentDir | Component::CurDir))
                    .any(|part| part == Component::ParentDir);
                // Whatever comes before it, such as `CDPATH=src`, can send it somewhere else.
                reading.is_unclear |= index > 0 || start > 0 || goes_back;
                is_elsewhere = true;
                // A pipe or a failure may keep the shell where it was, so both count.
                folders.extend(real_path(&cwd.join(folder)));
            }
        }
        reading.is_unclear |= line.commands.is_empty();
        reading.is_single &= !reading.is_unclear;
        reading
    }

    struct Line {
        commands: Vec<Vec<String>>,
        is_single: bool,
        /// With `|` or `&`, one command does not wait for the end of another.
        overlaps: bool,
    }

    /// `None` as soon as a character could mean more than itself.
    fn read_line(text: &str) -> Option<Line> {
        let mut commands = vec![Vec::new()];
        let mut is_single = true;
        let mut overlaps = false;
        let mut word: Option<String> = None;
        let mut rest = text;
        loop {
            if word.is_none() {
                rest = after_quiet_redirection(rest).unwrap_or(rest);
            }
            let mut characters = rest.chars();
            let Some(character) = characters.next() else {
                break;
            };
            rest = characters.as_str();
            match character {
                // `git &>/dev/null push` is one command in bash and two in sh.
                '&' if rest.starts_with('>') => return None,
                ' ' | '\t' | '\n' | ';' | '&' | '|' => {
                    commands.last_mut()?.extend(word.take());
                    if !matches!(character, ' ' | '\t') {
                        is_single = false;
                        if matches!(character, '&' | '|') {
                            let doubled = rest.strip_prefix(character);
                            overlaps |= doubled.is_none();
                            rest = doubled.unwrap_or(rest);
                        }
                        commands.push(Vec::new());
                    }
                }
                '\'' => {
                    let (quoted, after) = rest.split_once('\'')?;
                    word.get_or_insert_default().push_str(quoted);
                    rest = after;
                }
                '"' => {
                    let word = word.get_or_insert_default();
                    let mut characters = rest.chars();
                    loop {
                        match characters.next()? {
                            '"' => break,
                            '$' | '`' => return None,
                            '\\' => match characters.next()? {
                                '\n' => return None,
                                next if "$`\"\\".contains(next) => word.push(next),
                                next => word.extend(['\\', next]),
                            },
                            next => word.push(next),
                        }
                    }
                    rest = characters.as_str();
                }
                // Here `=` names a program in zsh and `~` a home directory, also after `''`.
                '=' | '~' if word.as_ref().is_none_or(String::is_empty) => return None,
                '~' if word.as_ref()?.ends_with(['=', ':']) => return None,
                _ if character.is_alphanumeric() || "_@%+=:,./^~-".contains(character) => {
                    word.get_or_insert_default().push(character);
                }
                _ => return None,
            }
        }
        commands.last_mut()?.extend(word);
        commands.retain(|words| !words.is_empty());
        if commands.iter().map(Vec::len).sum::<usize>() > WORD_LIMIT {
            return None;
        }
        Some(Line {
            commands,
            is_single,
            overlaps,
        })
    }

    /// `2>&1` and `>/dev/null` change no file.
    fn after_quiet_redirection(text: &str) -> Option<&str> {
        let arrow = text.strip_prefix(['1', '2']).unwrap_or(text);
        let rest = [">&1", ">&2", ">/dev/null", "> /dev/null"]
            .iter()
            .find_map(|redirection| arrow.strip_prefix(redirection))?;
        let ends_there = rest.is_empty() || rest.starts_with([' ', '\t', '\n', ';', '&', '|']);
        ends_there.then_some(rest)
    }

    /// Codex sends every command as `/bin/zsh -lc '<script>'`. Takes off this one layer only.
    fn script_of(words: &[String]) -> Option<&str> {
        let [shell, option, script] = words else {
            return None;
        };
        let (folder, name) = shell.rsplit_once('/')?;
        let is_shell = ["bash", "sh", "zsh"].contains(&name)
            && ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"].contains(&folder);
        (is_shell && ["-c", "-lc"].contains(&option.as_str())).then_some(script)
    }

    fn is_plain(words: &[String]) -> bool {
        let Some((program, arguments)) = words.split_first() else {
            return true;
        };
        let is_listed = |name: &str| {
            NOT_PLAIN
                .iter()
                .any(|names| names.split(' ').any(|other| other == name))
        };
        let mut name = program_name(program);
        // Homebrew's `genv` is `env`.
        if let Some(rest) = name.strip_prefix('g')
            && (is_listed(rest) || rest == "find")
        {
            name = rest.into();
        }
        let starts_with = |starts: &[&str]| {
            arguments
                .iter()
                .any(|word| starts.iter().any(|start| word.starts_with(start)))
        };
        // Short options can share one dash, as in `npx -yc`.
        let has_short = |words: &[String], wanted: &[char]| {
            words.iter().any(|word| {
                let letters = word.split('=').next().unwrap_or_default();
                letters.strip_prefix('-').is_some_and(|letters| {
                    letters.contains(wanted)
                        && letters.chars().all(|letter| letter.is_ascii_alphabetic())
                })
            })
        };
        // What follows the program that a runner starts belongs to that program. Only npm reads
        // all of it.
        let started = after_any(RUNNERS, words).filter(|_| name != "python");
        let runs_a_line = started.is_some_and(|rest| {
            let programs = subcommands(rest).collect::<Vec<_>>();
            let own = match programs.last() {
                Some((_, after)) if name != "npm" => &rest[..rest.len() - after.len()],
                _ => rest,
            };
            has_short(own, &['c'])
                || own.iter().any(|word| {
                    ["-c", "--call", "---", "--shell-mode"]
                        .iter()
                        .any(|start| word.starts_with(start))
                })
                || programs.iter().any(|(_, after)| {
                    let command = &rest[rest.len() - after.len() - 1..];
                    let is_runner = after_any(RUNNERS, command).is_some();
                    is_runner && program_name(&command[0]) != "python" || !is_plain(command)
                })
        });
        !is_listed(&name)
            && !runs_a_line
            // Without a file it runs what it is sent.
            && !(SHELLS.contains(&name.as_str())
                && (arguments.is_empty() || starts_with(&["-", "+"])))
            && !(COUNTING.contains(&name.as_str())
                && arguments.iter().any(|word| word.contains(['$', '`'])))
            // They can write to a variable, and an escape in the text can stand for a `$`.
            && !(["print", "printf"].contains(&name.as_str())
                && arguments
                    .iter()
                    .any(|word| word.starts_with('-') && word.contains('v')))
            && !(["fd", "fdfind"].contains(&name.as_str())
                && (has_short(arguments, &['x', 'X']) || starts_with(&["-x", "-X", "--exec"])))
            && !(name == "find" && starts_with(&["-delete", "-exec", "-fls", "-fprint", "-ok"]))
            && !(matches!(name.as_str(), "cd" | "pushd")
                && !matches!(arguments, [folder] if !folder.starts_with(['-', '+'])))
    }

    fn is_outward(words: &[String]) -> bool {
        let runs = |words: &[String]| {
            after_any(OUTWARD, words).is_some()
                || words.len() > 1 && program_name(&words[0]) == "git" && !only_reads(words)
        };
        let is_a_path = |word: &String| word.contains('/') && !word.starts_with('/');
        let Some((program, arguments)) = words.split_first() else {
            return false;
        };
        let is_named = |program: &str| {
            let name = program_name(program);
            ONLY_OUTWARD.contains(&name.as_str()) || name.starts_with("git-")
        };
        // A folder can have the name of one of these programs too.
        runs(words)
            || !is_a_path(program) && is_named(program)
            || after_any(RUNNERS, words)
                .and_then(|rest| subcommands(rest).last())
                .is_some_and(|(program, _)| is_named(program))
            || (after_any(RUNNERS, words).is_some() || after_any(&["pnpm|yarn"], words).is_some())
                && (0..arguments.len()).any(|start| {
                    let is_folder =
                        is_a_path(&arguments[start]) && program_name(&arguments[start]) == "git";
                    !is_folder && runs(&arguments[start..])
                })
    }

    /// The command comes right after `git`, because an option before it can change its meaning.
    fn only_reads(words: &[String]) -> bool {
        let is_read = GIT_READS.iter().any(|rule| {
            let names = rule.split(' ').map(|names| names.split('|'));
            names
                .zip(words)
                .skip(1)
                .all(|(mut names, word)| names.any(|name| name == word))
                && words.len() >= rule.split(' ').count()
        });
        let talks = ["fetch", "grep", "ls-remote"].contains(&words[1].as_str());
        is_read
            && words[2..].iter().all(|word| {
                // These write a file, start a program or name a ref to change.
                !word.starts_with("--ou")
                    && !word.starts_with("--ext")
                    && !(talks && word.starts_with(['-', '+']))
                    && !(words[1] == "fetch" && word.contains(':'))
                    // Takes `--list` or `--show-current` back, and then a name is a new branch.
                    && !(words[1] == "branch"
                        && (word.starts_with("--no-l") || word.starts_with("--no-s")))
            })
    }

    /// Whether one of the paths in `word` lies outside the folders of this run, or in `.git`.
    /// Nothing that a Studio does outside the sandbox needs one.
    fn leads_out(word: &str, folders: &[PathBuf], roots: &[&Path]) -> bool {
        // An address is not a path, but what stands around it can be one.
        let mut around = String::new();
        let mut rest = word;
        while let Some((before, after)) = rest.split_once("://") {
            let start = before
                .rfind(|character: char| !character.is_ascii_alphanumeric())
                .map_or(0, |index| index + 1);
            if folded(&before[start..]) == "file" {
                return true;
            }
            around.push_str(&before[..start]);
            rest = &after[after.find([' ', ',', '\n']).unwrap_or(after.len())..];
        }
        around.push_str(rest);
        let leaves = |path: &str| {
            folders.iter().any(|folder| {
                real_path(&folder.join(path)).is_none_or(|path| {
                    !roots.iter().any(|root| path.starts_with(root))
                        || path
                            .iter()
                            .any(|part| folded(&part.to_string_lossy()) == ".git")
                })
            })
        };
        // Too long for the name of a file, so it is some other text.
        let is_short = |path: &&str| Path::new(path).iter().all(|part| part.len() < 256);
        // `-C../other` has its value in the same word, and `-xzC../other` after more letters.
        let is_option = word.starts_with('-') && !word.starts_with("--");
        let letters = word
            .char_indices()
            .skip(1)
            .take_while(|(_, letter)| is_option && letter.is_ascii_alphanumeric());
        let mut values = letters
            .map(|(index, _)| &word[index + 1..])
            .filter(is_short)
            // The `/lib` of `-Isrc/lib` is not a place, and the `/etc` of `-xC/etc` is one.
            .filter(|value| {
                let top = Path::new(value).components().take(2).collect::<PathBuf>();
                word.len() - value.len() == 2 || !value.starts_with('/') || top.exists()
            });
        // A folder can be called `a:`, so an address is looked at as a path too.
        let address = word.contains("://").then_some(word);
        address
            .into_iter()
            .chain(around.split(['=', ':', ',', '@']))
            .filter(is_short)
            .any(leaves)
            || values.any(leaves)
    }

    /// Also `A+=1`, and the names that only zsh takes, such as `1`.
    pub fn is_assignment(text: &str) -> bool {
        text.split_once('=').is_some_and(|(name, _)| {
            let name = name.strip_suffix('+').unwrap_or(name);
            !name.is_empty()
                && name
                    .chars()
                    .all(|character| character.is_alphanumeric() || character == '_')
        })
    }

    /// `python` for `/usr/bin/python3.12`, and `vsce` for `@vscode/vsce@latest`.
    pub fn program_name(word: &str) -> String {
        let name = folded(word.rsplit('/').next().unwrap_or_default());
        if name.starts_with("python") {
            return "python".into();
        }
        match name.find(['@', '=']) {
            Some(end) if end > 0 => name[..end].into(),
            _ => name,
        }
    }

    /// What follows the first rule that `words` start with. A rule is the program and its
    /// subcommands, with `|` between alternatives.
    fn after_any<'a>(rules: &[&str], words: &'a [String]) -> Option<&'a [String]> {
        let (first, arguments) = words.split_first()?;
        let program = program_name(first);
        rules.iter().find_map(|rule| {
            let mut parts = rule.split(' ');
            let is_program = parts.next()?.split('|').any(|name| name == program);
            is_program.then(|| after_subcommands(parts, arguments))?
        })
    }

    fn after_subcommands<'a, 'b>(
        mut parts: impl Iterator<Item = &'b str>,
        arguments: &'a [String],
    ) -> Option<&'a [String]> {
        let Some(names) = parts.next() else {
            return Some(arguments);
        };
        // What can follow a later match can follow the first one too.
        let (_, rest) = subcommands(arguments).find(|(found, _)| {
            // npm takes `publi` for `publish`.
            let is_short_for = |name: &str| found.len() > 2 && name.starts_with(found);
            names
                .split('|')
                .any(|name| name == *found || is_short_for(name))
        })?;
        after_subcommands(parts, rest)
    }

    /// The word that can be the subcommand, with what follows it. After an option there are two:
    /// `-w` in `npm -w web publish` takes a value and `--locked` in `cargo --locked publish` does
    /// not.
    fn subcommands(arguments: &[String]) -> impl Iterator<Item = (&str, &[String])> {
        let mut may_be_value = false;
        let mut is_over = false;
        arguments
            .iter()
            .enumerate()
            .filter_map(move |(index, word)| {
                // `+nightly` picks a toolchain.
                if word.starts_with(['-', '+']) {
                    let takes_none = ["--", "-y", "--yes"].contains(&word.as_str());
                    may_be_value = word.starts_with('-') && !word.contains('=') && !takes_none;
                    return None;
                }
                let is_next = !is_over;
                is_over |= !std::mem::take(&mut may_be_value);
                is_next.then(|| (word.as_str(), &arguments[index + 1..]))
            })
    }
}
