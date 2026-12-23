//! Reads what is related to one symbol. The language server answers for the code itself, Git for
//! the history, and nothing is stored in between.

use std::{cmp::Reverse, path::PathBuf, sync::Arc, time::Duration};

use agent_symbols::{FileSymbol, file_symbols};
use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use futures::FutureExt as _;
use git::repository::RepoPath;
use gpui::{App, AppContext as _, AsyncApp, Entity, SharedString};
use language::{Buffer, BufferSnapshot, Location, Point, ToOffset as _, ToPoint as _};
use project::{CallHierarchyItem, Project, ProjectPath};
use text::BufferId;

use crate::graph::{Edge, Group, MAX_NODES, Node, Target};

/// How many commits that changed the file are read, at most.
pub const HISTORY_COMMITS: usize = 500;
const HISTORY_TIMEOUT: Duration = Duration::from_secs(20);
/// A commit this large says nothing about which files belong together.
const LARGE_COMMIT_FILES: usize = 50;
const MAX_CHANGED_WITH: usize = 20;
/// Nearly everything a server knows is far more than a canvas can show, so the rest is only
/// counted.
const MAX_REFERENCES: usize = 300;
/// How many symbols per direction and hop are asked about their own calls.
const MAX_FOLLOWED: usize = 12;
const DEFINITION_TIMEOUT: Duration = Duration::from_secs(3);

/// The symbol in the middle, or a whole file when the cursor was in no symbol.
#[derive(Clone)]
pub struct Focus {
    pub path: ProjectPath,
    pub abs_path: PathBuf,
    pub project_root: PathBuf,
    pub buffer: Entity<Buffer>,
    pub symbol: Option<FileSymbol>,
}

impl Focus {
    pub fn title(&self) -> SharedString {
        match &self.symbol {
            Some(symbol) => display_name(symbol),
            None => self.file_name(),
        }
    }

    pub fn file_name(&self) -> SharedString {
        file_name(&self.path)
    }

    pub fn kind(&self) -> Option<SharedString> {
        match &self.symbol {
            Some(symbol) => symbol.kind.map(SharedString::new_static),
            None => Some(ui_text::text!("file")),
        }
    }

    /// What the change history calls this symbol. A change outside every symbol is noted under
    /// its file's path.
    pub fn note_symbol(&self) -> String {
        match &self.symbol {
            Some(symbol) => symbol.name.clone(),
            None => self.path.path.as_unix_str().to_owned(),
        }
    }
}

pub fn file_name(path: &ProjectPath) -> SharedString {
    path.path
        .file_name()
        .unwrap_or_else(|| path.path.as_unix_str())
        .to_owned()
        .into()
}

/// `PermissionBroker/check` rather than `impl Gate for permissions::PermissionBroker<T>::check`.
pub fn display_name(symbol: &FileSymbol) -> SharedString {
    if symbol.kind == Some("impl") {
        return symbol.name.clone().into();
    }
    let Some((parent, own)) = symbol.name.rsplit_once("::") else {
        return symbol.name.clone().into();
    };
    let parent = match impl_header(parent) {
        Some((_, implementer)) => implementer,
        None => parent.rsplit("::").next().unwrap_or(parent),
    };
    format!("{parent}/{own}").into()
}

fn base_type(name: &str) -> &str {
    let name = name.split(['<', ' ']).next().unwrap_or(name);
    name.rsplit("::").next().unwrap_or(name)
}

/// The trait, if any, and the type of an `impl` block's header.
fn impl_header(header: &str) -> Option<(Option<&str>, &str)> {
    let header = header.strip_prefix("unsafe ").unwrap_or(header);
    let mut rest = header.strip_prefix("impl")?;
    if rest.starts_with('<') {
        let mut depth = 0;
        let end = rest.char_indices().find_map(|(index, character)| {
            match character {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(index + 1)
        })?;
        rest = rest.get(end..)?;
    }
    let rest = rest.strip_prefix(' ')?;
    Some(match rest.split_once(" for ") {
        Some((interface, implementer)) => (Some(base_type(interface)), base_type(implementer)),
        None => (None, base_type(rest)),
    })
}

/// The innermost symbol around a 0-based row.
pub fn symbol_at(symbols: &[FileSymbol], row: u32) -> Option<&FileSymbol> {
    symbols
        .iter()
        .filter(|symbol| (symbol.start_line..=symbol.end_line).contains(&(row + 1)))
        .min_by_key(|symbol| symbol.end_line - symbol.start_line)
}

/// A place in the project's own files, or `None` in a dependency.
fn project_file(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &App,
) -> Option<(ProjectPath, PathBuf, PathBuf)> {
    let file = project::File::from_dyn(buffer.read(cx).file())?;
    let path = ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path.clone(),
    };
    let project = project.read(cx);
    let worktree = project.worktree_for_id(path.worktree_id, cx)?;
    let worktree = worktree.read(cx);
    worktree.is_visible().then(|| {
        (
            path.clone(),
            worktree.absolutize(&path.path),
            worktree.abs_path().to_path_buf(),
        )
    })
}

/// Focuses what the code at `position` is about: the definition of the name there, or else the
/// symbol around it.
pub async fn focus_at_cursor(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    position: text::Anchor,
    cx: &mut AsyncApp,
) -> Result<Focus> {
    let point = buffer.read_with(cx, |buffer, _| position.to_point(buffer));
    let definition = project.update(cx, |project, cx| project.definitions(buffer, point, cx));
    let timeout = cx.background_executor().timer(DEFINITION_TIMEOUT);
    let definition = futures::select_biased! {
        definition = definition.fuse() => definition,
        _ = timeout.fuse() => Ok(None),
    };
    let definition = match definition {
        Ok(found) => found
            .into_iter()
            .flatten()
            .find(|link| cx.update(|cx| project_file(project, &link.target.buffer, cx).is_some())),
        Err(error) => {
            log::debug!("no definition at the cursor: {error:#}");
            None
        }
    };
    match definition {
        Some(link) => {
            let target = link.target;
            let point = target
                .buffer
                .read_with(cx, |buffer, _| target.range.start.to_point(buffer));
            focus_at(project, &target.buffer, Some(point), cx).await
        }
        None => focus_at(project, buffer, Some(point), cx).await,
    }
}

/// Focuses the symbol at `position`, or the whole file without one.
pub async fn focus_at(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    position: Option<Point>,
    cx: &mut AsyncApp,
) -> Result<Focus> {
    let (path, abs_path, project_root) = cx
        .update(|cx| project_file(project, buffer, cx))
        .context("this file is not part of the project")?;
    let symbol = match position {
        Some(position) => {
            let symbols = file_symbols(project, buffer, &abs_path, cx).await?;
            symbol_at(&symbols, position.row).cloned()
        }
        None => None,
    };
    Ok(Focus {
        path,
        abs_path,
        project_root,
        buffer: buffer.clone(),
        symbol,
    })
}

pub async fn focus_target(
    project: &Entity<Project>,
    target: Target,
    cx: &mut AsyncApp,
) -> Result<Focus> {
    let buffer = project
        .update(cx, |project, cx| project.open_buffer(target.path, cx))
        .await?;
    focus_at(project, &buffer, target.position, cx).await
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerState {
    /// No language server runs for the file.
    Missing,
    Starting(SharedString),
    /// It answers, but may not know the whole project yet.
    Working(SharedString),
    Ready(SharedString),
}

struct Server {
    state: ServerState,
    calls: bool,
}

/// The server that answers about `buffer`'s code. Files often have more than one, such as a spell
/// checker, so one that knows references comes first.
fn server_for(project: &Entity<Project>, buffer: &Entity<Buffer>, cx: &mut App) -> Server {
    let lsp_store = project.read(cx).lsp_store();
    let is_local = project.read(cx).is_local();
    lsp_store.update(cx, |lsp_store, cx| {
        let working = |id| {
            lsp_store
                .language_server_statuses()
                .any(|(status, server)| status == id && !server.pending_work.is_empty())
        };
        let state = |id, name: SharedString| {
            if working(id) {
                ServerState::Working(name)
            } else {
                ServerState::Ready(name)
            }
        };
        if !is_local {
            let Some((worktree, language)) = project::File::from_dyn(buffer.read(cx).file())
                .map(|file| file.worktree_id(cx))
                .zip(buffer.read(cx).language().map(|language| language.name()))
            else {
                return Server {
                    state: ServerState::Missing,
                    calls: false,
                };
            };
            let found = lsp_store.language_server_statuses().find(|(_, status)| {
                status.worktree == Some(worktree)
                    && status.language_name.as_ref() == Some(&language)
            });
            return Server {
                state: found.map_or(ServerState::Missing, |(id, status)| {
                    state(id, status.name.0.clone())
                }),
                // Unknown here; the host leaves the answer empty when it cannot give one.
                calls: true,
            };
        }
        let (ids, mut running) = buffer.update(cx, |buffer, cx| {
            let running: Vec<_> = lsp_store
                .running_language_servers_for_local_buffer(buffer, cx)
                .map(|(_, server)| {
                    let capabilities = server.capabilities();
                    (
                        capabilities.references_provider.is_none(),
                        server.server_id(),
                        server.name().0,
                        capabilities.call_hierarchy_provider.is_some(),
                    )
                })
                .collect();
            let ids = lsp_store.language_servers_for_local_buffer(buffer, cx);
            (ids, running)
        });
        running.sort();
        if let Some((_, id, name, calls)) = running.into_iter().next() {
            return Server {
                state: state(id, name),
                calls,
            };
        }
        let starting = ids.into_iter().find_map(|id| {
            lsp_store
                .language_server_statuses()
                .find(|(status, _)| *status == id)
                .map(|(_, status)| status.name.0.clone())
        });
        Server {
            state: starting.map_or(ServerState::Missing, ServerState::Starting),
            calls: false,
        }
    })
}

pub fn server_state(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &mut App,
) -> ServerState {
    server_for(project, buffer, cx).state
}

#[derive(Clone, Debug)]
pub struct Structure {
    pub server: ServerState,
    pub calls_supported: bool,
    pub edges: Vec<Edge>,
    /// Calls into dependencies, which are counted but not drawn.
    pub outside: usize,
    /// References left out because there are too many.
    pub unread_references: usize,
    pub problem: Option<SharedString>,
}

type NodeKey = (ProjectPath, String);

struct Reader<'a> {
    project: &'a Entity<Project>,
    focus: &'a Focus,
    symbols: HashMap<BufferId, Arc<Vec<FileSymbol>>>,
    structure: Structure,
}

pub async fn read_structure(
    project: &Entity<Project>,
    focus: &Focus,
    depth: u32,
    cx: &mut AsyncApp,
) -> Structure {
    let server = cx.update(|cx| server_for(project, &focus.buffer, cx));
    let mut reader = Reader {
        project,
        focus,
        symbols: HashMap::default(),
        structure: Structure {
            server: server.state,
            calls_supported: server.calls,
            edges: Vec::new(),
            outside: 0,
            unread_references: 0,
            problem: None,
        },
    };
    let answers = matches!(
        reader.structure.server,
        ServerState::Ready(_) | ServerState::Working(_)
    );
    if let Some(symbol) = focus.symbol.as_ref().filter(|_| answers) {
        // A place is drawn once, under what says most about it.
        let mut known = HashSet::default();
        if server.calls {
            let calls = reader
                .read_calls(symbol.position, depth, &mut known, cx)
                .await;
            reader.keep_problem(calls);
        }
        if !matches!(symbol.kind, Some("fn" | "function" | "func" | "def")) {
            let implementations = reader.read_implementations(symbol, &mut known, cx).await;
            reader.keep_problem(implementations);
        }
        let references = reader.read_references(symbol, &known, cx).await;
        reader.keep_problem(references);
    }
    reader.read_tests_by_name(cx).await;
    reader.structure
}

impl Reader<'_> {
    /// One question the server cannot answer should not hide what it said to the others.
    fn keep_problem(&mut self, result: Result<()>) {
        if let Err(error) = result {
            log::warn!("code graph: {error:#}");
            self.structure
                .problem
                .get_or_insert_with(|| format!("{error:#}").into());
        }
    }

    async fn symbols(
        &mut self,
        buffer: &Entity<Buffer>,
        abs_path: &std::path::Path,
        cx: &mut AsyncApp,
    ) -> Arc<Vec<FileSymbol>> {
        let id = buffer.read_with(cx, |buffer, _| buffer.remote_id());
        if let Some(symbols) = self.symbols.get(&id) {
            return symbols.clone();
        }
        let symbols = match file_symbols(self.project, buffer, abs_path, cx).await {
            Ok(symbols) => symbols,
            Err(error) => {
                log::debug!("no outline of {}: {error:#}", abs_path.display());
                Vec::new()
            }
        };
        let symbols = Arc::new(symbols);
        self.symbols.insert(id, symbols.clone());
        symbols
    }

    async fn call_node(
        &mut self,
        item: &CallHierarchyItem,
        cx: &mut AsyncApp,
    ) -> Option<(NodeKey, Node)> {
        let (path, abs_path, _) = cx.update(|cx| project_file(self.project, &item.buffer, cx))?;
        let point = item
            .buffer
            .read_with(cx, |buffer, _| item.selection_range.start.to_point(buffer));
        let symbols = self.symbols(&item.buffer, &abs_path, cx).await;
        let symbol = symbol_at(&symbols, point.row);
        let name = symbol.map_or_else(|| item.name.clone(), |symbol| symbol.name.clone());
        let node = Node {
            label: symbol.map_or_else(|| item.name.clone().into(), display_name),
            kind: symbol
                .and_then(|symbol| symbol.kind)
                .map(SharedString::new_static),
            target: Some(Target {
                path: path.clone(),
                position: Some(point),
            }),
        };
        Some(((path, name), node))
    }

    async fn read_calls(
        &mut self,
        position: Point,
        depth: u32,
        callers: &mut HashSet<NodeKey>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let items = self
            .project
            .update(cx, |project, cx| {
                project.prepare_call_hierarchy(&self.focus.buffer, position, cx)
            })
            .await
            .context("asking for calls")?;
        let Some(root) = items.into_iter().flatten().next() else {
            return Ok(());
        };
        for group in [Group::Callers, Group::Callees] {
            let mut seen = HashSet::default();
            let mut open = vec![(None, root.clone())];
            for hop in 1..=depth {
                let mut next = Vec::new();
                for (parent, item) in open.into_iter().take(MAX_FOLLOWED) {
                    let found: Vec<CallHierarchyItem> = match group {
                        Group::Callers => self
                            .project
                            .update(cx, |project, cx| project.incoming_calls(item, cx))
                            .await
                            .context("asking for callers")?
                            .into_iter()
                            .flatten()
                            .map(|call| call.from)
                            .collect(),
                        _ => self
                            .project
                            .update(cx, |project, cx| project.outgoing_calls(item, cx))
                            .await
                            .context("asking for calls")?
                            .into_iter()
                            .flatten()
                            .map(|call| call.to)
                            .collect(),
                    };
                    for item in found {
                        let Some((key, node)) = self.call_node(&item, cx).await else {
                            self.structure.outside += 1;
                            continue;
                        };
                        let is_focus =
                            key.0 == self.focus.path && key.1 == self.focus.note_symbol();
                        if is_focus || !seen.insert(key.clone()) {
                            continue;
                        }
                        if group == Group::Callers && hop == 1 {
                            callers.insert(key);
                        }
                        self.structure.edges.push(Edge {
                            group,
                            node,
                            hop,
                            parent,
                        });
                        next.push((Some(self.structure.edges.len() - 1), item));
                    }
                }
                open = next;
            }
        }
        Ok(())
    }

    async fn read_implementations(
        &mut self,
        symbol: &FileSymbol,
        known: &mut HashSet<NodeKey>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let found = self
            .project
            .update(cx, |project, cx| {
                project.implementations(&self.focus.buffer, symbol.position, cx)
            })
            .await
            .context("asking for implementations")?;
        let own_name =
            base_type(symbol.name.rsplit("::").next().unwrap_or(&symbol.name)).to_owned();
        let mut seen = HashSet::default();
        for link in found.into_iter().flatten().take(MAX_REFERENCES) {
            let target = link.target;
            let Some((path, abs_path, _)) =
                cx.update(|cx| project_file(self.project, &target.buffer, cx))
            else {
                self.structure.outside += 1;
                continue;
            };
            let point = target
                .buffer
                .read_with(cx, |buffer, _| target.range.start.to_point(buffer));
            let symbols = self.symbols(&target.buffer, &abs_path, cx).await;
            let Some(found) = symbol_at(&symbols, point.row) else {
                continue;
            };
            let label: SharedString = match impl_header(&found.name) {
                // Methods written directly on the type implement nothing.
                Some((None, _)) if found.kind == Some("impl") => continue,
                Some((Some(interface), implementer)) if found.kind == Some("impl") => {
                    let other = if implementer == own_name {
                        interface
                    } else {
                        implementer
                    };
                    other.to_owned().into()
                }
                _ => display_name(found),
            };
            let is_focus = path == self.focus.path && found.name == symbol.name;
            if is_focus || !seen.insert((path.clone(), found.name.clone())) {
                continue;
            }
            known.insert((path.clone(), found.name.clone()));
            self.structure.edges.push(Edge::near(
                Group::Implements,
                Node {
                    label,
                    kind: found.kind.map(SharedString::new_static),
                    target: Some(Target {
                        path,
                        position: Some(point),
                    }),
                },
            ));
        }
        Ok(())
    }

    async fn read_references(
        &mut self,
        symbol: &FileSymbol,
        known: &HashSet<NodeKey>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let found = self
            .project
            .update(cx, |project, cx| {
                project.references(&self.focus.buffer, symbol.position, cx)
            })
            .await
            .context("asking for references")?
            .unwrap_or_default();
        self.structure.unread_references = found.len().saturating_sub(MAX_REFERENCES);
        let mut seen = HashSet::default();
        let mut importing = HashSet::default();
        for location in found.into_iter().take(MAX_REFERENCES) {
            let Some((path, abs_path, _)) =
                cx.update(|cx| project_file(self.project, &location.buffer, cx))
            else {
                continue;
            };
            let (point, is_import) = location.buffer.read_with(cx, |buffer, _| {
                reference_place(&buffer.snapshot(), &location)
            });
            if is_import {
                if path != self.focus.path && importing.insert(path.clone()) {
                    let group = if looks_like_a_test(path.path.as_unix_str()) {
                        Group::CandidateTests
                    } else {
                        Group::Imports
                    };
                    self.structure
                        .edges
                        .push(Edge::near(group, file_node(path, self.focus)));
                }
                continue;
            }
            let symbols = self.symbols(&location.buffer, &abs_path, cx).await;
            let node = match symbol_at(&symbols, point.row) {
                Some(around) => {
                    // What a type is made of, and its own methods, belong to it.
                    let is_focus = path == self.focus.path
                        && (around.name == symbol.name
                            || impl_header(&around.name)
                                .is_some_and(|(_, implementer)| implementer == symbol.name));
                    let key = (path.clone(), around.name.clone());
                    if is_focus || known.contains(&key) || !seen.insert(key) {
                        continue;
                    }
                    Node {
                        label: display_name(around),
                        kind: around.kind.map(SharedString::new_static),
                        target: Some(Target {
                            path,
                            position: Some(point),
                        }),
                    }
                }
                None if seen.insert((path.clone(), String::new())) => file_node(path, self.focus),
                None => continue,
            };
            self.structure
                .edges
                .push(Edge::near(Group::References, node));
        }
        Ok(())
    }

    async fn read_tests_by_name(&mut self, cx: &mut AsyncApp) {
        let snapshots = self.project.read_with(cx, |project, cx| {
            project
                .visible_worktrees(cx)
                .map(|worktree| worktree.read(cx).snapshot())
                .collect::<Vec<_>>()
        });
        let focus = self.focus.path.clone();
        let named = cx
            .background_spawn(async move {
                let mut named = Vec::new();
                for snapshot in snapshots {
                    for entry in snapshot.files(false, 0) {
                        if is_test_of(entry.path.as_unix_str(), focus.path.as_unix_str()) {
                            named.push(ProjectPath {
                                worktree_id: snapshot.id(),
                                path: entry.path.clone(),
                            });
                        }
                        if named.len() >= MAX_NODES {
                            return named;
                        }
                    }
                }
                named
            })
            .await;
        let edges = &mut self.structure.edges;
        for path in named {
            let known = edges.iter().any(|edge| {
                edge.group == Group::CandidateTests
                    && edge
                        .node
                        .target
                        .as_ref()
                        .is_some_and(|target| target.path == path)
            });
            if !known {
                edges.push(Edge::near(
                    Group::CandidateTests,
                    file_node(path, self.focus),
                ));
            }
        }
    }
}

/// The folder is only named when the file is called like the focused one.
pub fn file_node(path: ProjectPath, focus: &Focus) -> Node {
    let folder = path.path.parent().and_then(|folder| folder.file_name());
    Node {
        label: match folder {
            Some(folder) if path != focus.path && file_name(&path) == focus.file_name() => {
                format!("{folder}/{}", file_name(&path)).into()
            }
            _ => file_name(&path),
        },
        kind: Some(ui_text::text!("file")),
        target: Some(Target {
            path,
            position: None,
        }),
    }
}

/// Where a reference is, and whether it only imports the name.
fn reference_place(snapshot: &BufferSnapshot, location: &Location) -> (Point, bool) {
    let point = location.range.start.to_point(snapshot);
    let offset = location.range.start.to_offset(snapshot);
    let mut node = snapshot.syntax_ancestor(offset..offset);
    while let Some(current) = node {
        let kind = current.kind();
        if kind.contains("import") || kind == "use_declaration" || kind == "preproc_include" {
            return (point, true);
        }
        node = current.parent();
    }
    (point, false)
}

fn stem(path: &str) -> (&str, &str) {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    (folder, name.split('.').next().unwrap_or(name))
}

pub fn looks_like_a_test(path: &str) -> bool {
    let (folder, name) = stem(path);
    let file = path.rsplit('/').next().unwrap_or(path);
    folder
        .split('/')
        .any(|folder| matches!(folder, "tests" | "test" | "__tests__"))
        || matches!(name, "tests" | "test")
        || name.starts_with("test_")
        || name.ends_with("_test")
        || name.ends_with("_tests")
        || name.ends_with("Test")
        || name.ends_with("Tests")
        || file.contains(".test.")
        || file.contains(".spec.")
}

/// Whether `candidate` is named like a test of `file`: `broker_tests.rs`, `broker/tests.rs`,
/// `test_broker.py`, `broker.spec.ts` or `tests/broker.rs`.
pub fn is_test_of(candidate: &str, file: &str) -> bool {
    if candidate == file || !looks_like_a_test(candidate) || looks_like_a_test(file) {
        return false;
    }
    let (file_folder, file_stem) = stem(file);
    // Entry points are named after their folder in most languages.
    let subject = match file_stem {
        "mod" | "lib" | "main" | "index" | "__init__" => {
            file_folder.rsplit('/').next().unwrap_or(file_folder)
        }
        stem => stem,
    };
    if subject.is_empty() || subject == "src" {
        return false;
    }
    let (folder, name) = stem(candidate);
    if matches!(name, "tests" | "test") {
        return folder.rsplit('/').next() == Some(subject);
    }
    let name = name.strip_prefix("test_").unwrap_or(name);
    let name = ["_tests", "_test", "Tests", "Test"]
        .into_iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name);
    name == subject
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedWith {
    pub path: ProjectPath,
    pub commits: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum History {
    /// The file is not in a local Git repository.
    NoRepository,
    Read {
        /// The commits that changed the file, up to [`HISTORY_COMMITS`].
        commits: usize,
        together: Vec<ChangedWith>,
    },
    Failed(SharedString),
}

/// Files that changed in at least two of the commits that changed `file`, most often first.
pub fn changed_together(commits: &[Vec<RepoPath>], file: &RepoPath) -> Vec<(RepoPath, usize)> {
    let mut counts: HashMap<&RepoPath, usize> = HashMap::default();
    for files in commits {
        if files.len() <= LARGE_COMMIT_FILES {
            for other in files.iter().filter(|other| *other != file) {
                *counts.entry(other).or_default() += 1;
            }
        }
    }
    let mut counts: Vec<_> = counts
        .into_iter()
        .filter(|(_, commits)| *commits >= 2)
        .map(|(path, commits)| (path.clone(), commits))
        .collect();
    counts.sort_by(|(path, commits), (other, more)| {
        (Reverse(commits), path).cmp(&(Reverse(more), other))
    });
    counts
}

pub async fn read_history(
    project: &Entity<Project>,
    path: &ProjectPath,
    cx: &mut AsyncApp,
) -> History {
    let found = project.read_with(cx, |project, cx| {
        project.is_local().then(|| {
            project
                .git_store()
                .read(cx)
                .repository_and_path_for_project_path(path, cx)
        })
    });
    let Some((repository, repository_path)) = found.flatten() else {
        return History::NoRepository;
    };
    let reading = repository.read_with(cx, |repository, cx| {
        repository.file_history_changed_files(vec![repository_path.clone()], HISTORY_COMMITS, cx)
    });
    let timeout = cx.background_executor().timer(HISTORY_TIMEOUT);
    let sets = futures::select_biased! {
        sets = reading.fuse() => sets,
        _ = timeout.fuse() => {
            return History::Failed(ui_text::text!("Git took too long to answer."));
        }
    };
    let commits = match sets {
        Ok(sets) => sets
            .into_iter()
            .next()
            .map(|history| history.file_sets)
            .unwrap_or_default(),
        Err(error) => {
            log::warn!("code graph: reading history: {error:#}");
            return History::Failed(ui_text::text!("Git couldn't read this file's history."));
        }
    };
    let (commits, counts) = cx
        .background_spawn(
            async move { (commits.len(), changed_together(&commits, &repository_path)) },
        )
        .await;
    let together = cx.update(|cx| {
        counts
            .into_iter()
            .filter_map(|(other, commits)| {
                let path = repository.read(cx).repo_path_to_project_path(&other, cx)?;
                // Deleted since.
                project.read(cx).entry_for_path(&path, cx)?;
                Some(ChangedWith { path, commits })
            })
            .take(MAX_CHANGED_WITH)
            .collect()
    });
    History::Read { commits, together }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbol(name: &str, kind: Option<&'static str>) -> FileSymbol {
        FileSymbol {
            name: name.into(),
            kind,
            start_line: 1,
            end_line: 1,
            position: Point::zero(),
        }
    }

    #[test]
    fn names_are_shortened_to_the_type_and_the_method() {
        for (name, kind, shown) in [
            ("PermissionBroker", Some("struct"), "PermissionBroker"),
            ("impl Broker::check", Some("fn"), "Broker/check"),
            (
                "impl<T: Into<U>> fmt::Display for a::Broker<T>::fmt",
                Some("fn"),
                "Broker/fmt",
            ),
            (
                "impl fmt::Display for a::B",
                Some("impl"),
                "impl fmt::Display for a::B",
            ),
            ("tests::checks::denies", Some("fn"), "checks/denies"),
        ] {
            assert_eq!(display_name(&symbol(name, kind)).as_ref(), shown);
        }
        assert_eq!(
            impl_header("unsafe impl<T> a::Gate<T> for Broker<T>"),
            Some((Some("Gate"), "Broker"))
        );
        assert_eq!(impl_header("impl Broker"), Some((None, "Broker")));
        assert_eq!(impl_header("implement"), None);
        assert_eq!(impl_header("impl<T"), None);
    }

    #[test]
    fn tests_are_matched_by_name() {
        for candidate in [
            "src/broker_tests.rs",
            "src/broker/tests.rs",
            "tests/broker.rs",
            "tests/test_broker.py",
            "src/broker.spec.ts",
            "src/BrokerTest.java",
        ] {
            let file = if candidate.contains("Broker") {
                "src/Broker.java"
            } else {
                "src/broker.rs"
            };
            assert!(is_test_of(candidate, file), "{candidate}");
        }
        for candidate in [
            "src/broker.rs",
            "src/policy_tests.rs",
            "src/tests.rs",
            "src/broker_view.rs",
            "src/broker.md",
        ] {
            assert!(!is_test_of(candidate, "src/broker.rs"), "{candidate}");
        }
        assert!(is_test_of("a/broker/tests.rs", "a/broker/mod.rs"));
        assert!(!is_test_of("src/tests.rs", "src/lib.rs"));
        assert!(
            !is_test_of("tests/a_test.rs", "tests/a.rs"),
            "a test of a test"
        );
    }

    #[test]
    fn files_that_changed_together_are_ranked_and_large_commits_are_skipped() {
        let path = |name: &str| RepoPath::new(name).expect("path");
        let file = path("a.rs");
        let mut commits = vec![
            vec![file.clone(), path("b.rs"), path("c.rs")],
            vec![file.clone(), path("b.rs")],
            vec![file.clone(), path("b.rs"), path("d.rs"), path("c.rs")],
            vec![file.clone()],
        ];
        let large: Vec<_> = (0..LARGE_COMMIT_FILES + 1)
            .map(|index| path(&format!("generated/{index}")))
            .chain([path("d.rs")])
            .collect();
        commits.push(large);
        assert_eq!(
            changed_together(&commits, &file),
            [(path("b.rs"), 3), (path("c.rs"), 2)]
        );
        assert!(changed_together(&[], &file).is_empty());
    }
}
