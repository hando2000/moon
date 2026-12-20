use std::{ops::Range, sync::atomic::AtomicBool};

use editor::{Editor, SelectionEffects, scroll::Autoscroll};
use fuzzy_nucleo::{
    Case, LengthPenalty, PathMatchCandidateSet as NucleoPathSet, StringMatchCandidate,
};
use gpui::{App, Entity, SharedString, Task, TaskExt, Window};
use project::{
    ProjectPath, WorktreeId,
    search::{SearchQuery, SearchResult},
};
use text::{Point, ToPoint};
use util::{ResultExt, paths::PathStyle, rel_path::RelPath};
use workspace::Workspace;
use workspace_spi::{ConfirmKind, MoonBarItem, MoonBarMode, MoonBarProvider, MoonBarQuery};

pub fn builtin_providers() -> Vec<std::rc::Rc<dyn MoonBarProvider>> {
    vec![
        std::rc::Rc::new(FilesProvider),
        std::rc::Rc::new(CommandsProvider),
        std::rc::Rc::new(FileSymbolsProvider),
        std::rc::Rc::new(TextProvider),
        std::rc::Rc::new(LineProvider),
    ]
}

fn note(id: &str, label: &str) -> MoonBarItem {
    MoonBarItem::new(format!("note:{id}"), label)
}

fn ranges_from_positions(label: &str, positions: &[usize]) -> Vec<Range<usize>> {
    positions
        .iter()
        .copied()
        .filter_map(|start| {
            let next = label.get(start..)?.chars().next()?;
            Some(start..start + next.len_utf8())
        })
        .collect()
}

fn active_editor(window: &Window, cx: &App) -> Option<Entity<Editor>> {
    Workspace::for_window(window, cx)?
        .read(cx)
        .active_item(cx)?
        .act_as::<Editor>(cx)
}

fn project_path_from_unix(worktree_id: usize, path: &str) -> Option<ProjectPath> {
    let relative = RelPath::from_unix_str(path).ok()?;
    Some(ProjectPath {
        worktree_id: WorktreeId::from_usize(worktree_id),
        path: relative.into_arc(),
    })
}

struct FilesProvider;

impl MoonBarProvider for FilesProvider {
    fn mode(&self) -> MoonBarMode {
        MoonBarMode::Files
    }

    fn placeholder(&self) -> SharedString {
        "Search files".into()
    }

    fn query(
        &self,
        query: MoonBarQuery,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Vec<MoonBarItem>> {
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return Task::ready(Vec::new());
        };
        let project = workspace.read(cx).project().clone();
        let candidate_sets = file_candidate_sets(&project, cx);
        let text = query.text.to_string();
        let executor = cx.background_executor().clone();
        window.spawn(cx, async move |_| {
            if text.is_empty() {
                return first_files(&candidate_sets, 50);
            }
            let matches = fuzzy_nucleo::match_path_sets(
                candidate_sets.as_slice(),
                &text,
                &None,
                Case::Ignore,
                100,
                &AtomicBool::new(false),
                executor,
            )
            .await;
            let style = candidate_sets
                .first()
                .map(|set| set.path_style())
                .unwrap_or_else(PathStyle::local);
            matches
                .into_iter()
                .map(|matched| {
                    file_item(
                        matched.worktree_id,
                        &matched.path,
                        style,
                        &matched.positions,
                    )
                })
                .collect()
        })
    }

    fn confirm(&self, item: &MoonBarItem, kind: ConfirmKind, window: &mut Window, cx: &mut App) {
        let Some((worktree_id, path)) = parse_file_id(&item.id) else {
            return;
        };
        let Some(project_path) = project_path_from_unix(worktree_id, path) else {
            return;
        };
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        workspace.update(cx, |workspace, cx| {
            let pane = if kind == ConfirmKind::Secondary {
                Some(workspace.adjacent_pane(window, cx).downgrade())
            } else {
                None
            };
            workspace
                .open_path(project_path, pane, true, window, cx)
                .detach_and_log_err(cx);
        });
    }
}

fn parse_file_id(id: &str) -> Option<(usize, &str)> {
    let rest = id.strip_prefix("file:")?;
    let (worktree_id, path) = rest.split_once(':')?;
    Some((worktree_id.parse().ok()?, path))
}

fn file_candidate_sets(
    project: &Entity<project::Project>,
    cx: &App,
) -> Vec<project::PathMatchCandidateSet> {
    let store = project.read(cx).worktree_store();
    store
        .read(cx)
        .visible_worktrees_and_single_files(cx)
        .map(|worktree| {
            let worktree = worktree.read(cx);
            project::PathMatchCandidateSet {
                snapshot: worktree.snapshot(),
                include_ignored: worktree.root_entry().is_some_and(|entry| entry.is_ignored),
                include_root_name: false,
                candidates: project::Candidates::Files,
            }
        })
        .collect()
}

pub(crate) const FILES_GROUP: &str = "Files";
pub(crate) const COMMANDS_GROUP: &str = "Commands";
pub(crate) const SYMBOLS_GROUP: &str = "Symbols";
pub(crate) const TEXT_GROUP: &str = "Text";

/// A Files row shows the file name with its directory dimmed after it, so the
/// fuzzy positions over the whole path are moved onto the name alone.
fn file_item(
    worktree_id: usize,
    path: &RelPath,
    style: PathStyle,
    positions: &[usize],
) -> MoonBarItem {
    let full = path.display(style).to_string();
    let (name, directory) = split_file_label(&full, path.file_name());
    let name_start = full.len() - name.len();
    let name_positions: Vec<usize> = positions
        .iter()
        .filter_map(|position| position.checked_sub(name_start))
        .collect();
    let highlights = ranges_from_positions(name, &name_positions);
    let id = format!("file:{worktree_id}:{}", path.as_unix_str());
    let item = MoonBarItem::new(id, name.to_string())
        .with_highlights(highlights)
        .with_group(FILES_GROUP);
    match directory {
        Some(directory) => item.with_detail(directory.to_string()),
        None => item,
    }
}

/// Splits a displayed path into its file name and the directory before it.
pub(crate) fn split_file_label<'a>(
    full: &'a str,
    file_name: Option<&str>,
) -> (&'a str, Option<&'a str>) {
    let name_start = match file_name {
        Some(name) if full.ends_with(name) => full.len() - name.len(),
        _ => full.rfind(['/', '\\']).map_or(0, |index| index + 1),
    };
    let name = full.get(name_start..).unwrap_or(full);
    let directory = full
        .get(..name_start)
        .map(|directory| directory.trim_end_matches(['/', '\\']))
        .filter(|directory| !directory.is_empty());
    (name, directory)
}

fn first_files(sets: &[project::PathMatchCandidateSet], limit: usize) -> Vec<MoonBarItem> {
    let mut items = Vec::new();
    for set in sets {
        let style = set.path_style();
        let worktree_id = set.id();
        for candidate in set.candidates(0) {
            if items.len() == limit {
                return items;
            }
            items.push(file_item(worktree_id, &candidate.path, style, &[]));
        }
    }
    items
}

struct CommandsProvider;

impl MoonBarProvider for CommandsProvider {
    fn mode(&self) -> MoonBarMode {
        MoonBarMode::Commands
    }

    fn placeholder(&self) -> SharedString {
        "Run a command".into()
    }

    fn query(
        &self,
        query: MoonBarQuery,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Vec<MoonBarItem>> {
        let commands: Vec<(SharedString, String, String)> = window
            .available_actions(cx)
            .into_iter()
            .map(|action| {
                let name = action.name();
                let (group, label) = humanize_action_name(name);
                (SharedString::from(name), label, group)
            })
            .collect();
        let text = query.text.to_string();
        let executor = cx.background_executor().clone();
        window.spawn(cx, async move |_| {
            let candidates: Vec<_> = commands
                .iter()
                .enumerate()
                .map(|(index, (_, label, _))| StringMatchCandidate::new(index, label.clone()))
                .collect();
            let matches = fuzzy_nucleo::match_strings_async(
                &candidates,
                &text,
                Case::Smart,
                LengthPenalty::Off,
                50,
                &AtomicBool::new(false),
                executor,
            )
            .await;
            matches
                .into_iter()
                .filter_map(|matched| {
                    let (name, label, group) = commands.get(matched.candidate_id)?;
                    let highlights = ranges_from_positions(label, &matched.positions);
                    Some(
                        MoonBarItem::new(name.clone(), label.clone())
                            .with_highlights(highlights)
                            .with_detail(group.clone())
                            .with_group(COMMANDS_GROUP),
                    )
                })
                .collect()
        })
    }

    fn confirm(&self, item: &MoonBarItem, _kind: ConfirmKind, window: &mut Window, cx: &mut App) {
        let name = item.id.clone();
        if let Some(action) = window
            .available_actions(cx)
            .into_iter()
            .find(|action| action.name() == name.as_ref())
        {
            window.dispatch_action(action, cx);
        }
    }
}

fn humanize_action_name(name: &str) -> (String, String) {
    let (namespace, action) = name.split_once("::").unwrap_or(("moon", name));
    let mut label = String::new();
    for ch in action.replace('_', " ").chars() {
        if ch.is_uppercase() && !label.is_empty() && !label.ends_with(' ') {
            label.push(' ');
        }
        label.push(ch);
    }
    (namespace.replace('_', " "), label)
}

struct FileSymbolsProvider;

impl MoonBarProvider for FileSymbolsProvider {
    fn mode(&self) -> MoonBarMode {
        MoonBarMode::FileSymbols
    }

    fn placeholder(&self) -> SharedString {
        "Search symbols in this file".into()
    }

    fn query(
        &self,
        query: MoonBarQuery,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Vec<MoonBarItem>> {
        let Some(editor) = active_editor(window, cx) else {
            return Task::ready(vec![note(
                "file-symbols",
                "Open a file to search its symbols",
            )]);
        };
        let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else {
            return Task::ready(vec![note(
                "file-symbols",
                "Open a file to search its symbols",
            )]);
        };
        let buffer_id = buffer.read(cx).remote_id();
        let outline = editor.update(cx, |editor, cx| editor.buffer_outline_items(buffer_id, cx));
        let text = query.text.to_string();
        let executor = cx.background_executor().clone();
        window.spawn(cx, async move |cx| {
            let outline = outline.await;
            let candidates: Vec<_> = outline
                .iter()
                .enumerate()
                .map(|(index, item)| StringMatchCandidate::new(index, item.text.clone()))
                .collect();
            let matches = fuzzy_nucleo::match_strings_async(
                &candidates,
                &text,
                Case::Smart,
                LengthPenalty::Off,
                50,
                &AtomicBool::new(false),
                executor,
            )
            .await;
            let Some(snapshot) = cx.update(|_, cx| buffer.read(cx).snapshot().text).log_err()
            else {
                return Vec::new();
            };
            matches
                .into_iter()
                .filter_map(|matched| {
                    let item = outline.get(matched.candidate_id)?;
                    let point = item.range.start.to_point(&snapshot);
                    let highlights = ranges_from_positions(&item.text, &matched.positions);
                    let id = format!("sym:{}:{}", point.row, point.column);
                    Some(
                        MoonBarItem::new(id, item.text.clone())
                            .with_highlights(highlights)
                            .with_group(SYMBOLS_GROUP),
                    )
                })
                .collect()
        })
    }

    fn confirm(&self, item: &MoonBarItem, _kind: ConfirmKind, window: &mut Window, cx: &mut App) {
        let Some((row, column)) = parse_point_id(&item.id, "sym:") else {
            return;
        };
        jump_in_active_editor(row, column, window, cx);
    }
}

struct LineProvider;

impl MoonBarProvider for LineProvider {
    fn mode(&self) -> MoonBarMode {
        MoonBarMode::Line
    }

    fn placeholder(&self) -> SharedString {
        "Go to line".into()
    }

    fn query(
        &self,
        query: MoonBarQuery,
        window: &mut Window,
        _cx: &mut App,
    ) -> Task<Vec<MoonBarItem>> {
        if active_editor(window, _cx).is_none() {
            return Task::ready(vec![note("line", "Open a file to jump to a line")]);
        }
        let Some((row, column)) = parse_line_query(&query.text) else {
            return Task::ready(vec![note("line", "Enter a line like 12 or 12:4")]);
        };
        let label = if column == 0 {
            format!("Line {}", row + 1)
        } else {
            format!("Line {}, column {}", row + 1, column + 1)
        };
        Task::ready(vec![MoonBarItem::new(
            format!("goto:{row}:{column}"),
            label,
        )])
    }

    fn confirm(&self, item: &MoonBarItem, _kind: ConfirmKind, window: &mut Window, cx: &mut App) {
        let Some((row, column)) = parse_point_id(&item.id, "goto:") else {
            return;
        };
        jump_in_active_editor(row, column, window, cx);
    }
}

fn parse_line_query(query: &str) -> Option<(u32, u32)> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    let (line, column) = match query.split_once(':') {
        Some((line, column)) => (line.trim(), column.trim()),
        None => (query, "1"),
    };
    let line: u32 = line.parse().ok()?;
    let column: u32 = if column.is_empty() {
        1
    } else {
        column.parse().ok()?
    };
    if line == 0 || column == 0 {
        return None;
    }
    Some((line - 1, column - 1))
}

fn parse_point_id(id: &str, prefix: &str) -> Option<(u32, u32)> {
    let rest = id.strip_prefix(prefix)?;
    let (row, column) = rest.split_once(':')?;
    Some((row.parse().ok()?, column.parse().ok()?))
}

fn jump_in_active_editor(row: u32, column: u32, window: &mut Window, cx: &mut App) {
    let Some(editor) = active_editor(window, cx) else {
        return;
    };
    let point = Point::new(row, column);
    editor.update(cx, |editor, cx| {
        editor.change_selections(
            SelectionEffects::scroll(Autoscroll::center()),
            window,
            cx,
            |selections| selections.select_ranges([point..point]),
        );
    });
}

struct TextProvider;

impl MoonBarProvider for TextProvider {
    fn mode(&self) -> MoonBarMode {
        MoonBarMode::Text
    }

    fn placeholder(&self) -> SharedString {
        "Search text".into()
    }

    fn query(
        &self,
        query: MoonBarQuery,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Vec<MoonBarItem>> {
        if query.text.is_empty() {
            return Task::ready(Vec::new());
        }
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return Task::ready(Vec::new());
        };
        let project = workspace.read(cx).project().clone();
        let search = match SearchQuery::text(
            query.text.to_string(),
            false,
            false,
            false,
            util::paths::PathMatcher::default(),
            util::paths::PathMatcher::default(),
            false,
            None,
        ) {
            Ok(search) => search,
            Err(error) => {
                return Task::ready(vec![
                    note("text", "Search failed").with_detail(error.to_string()),
                ]);
            }
        };
        let results = project.update(cx, |project, cx| project.search(search, cx));
        window.spawn(cx, async move |cx| {
            let project::SearchResults { task_handle, rx } = results;
            let mut items = Vec::new();
            while items.len() < 50 {
                let Ok(result) = rx.recv().await else {
                    break;
                };
                match result {
                    SearchResult::LimitReached => break,
                    SearchResult::WaitingForScan | SearchResult::Searching => continue,
                    SearchResult::Buffer { buffer, ranges } => {
                        let hit = cx.update(|_, cx| {
                            let buffer = buffer.read(cx);
                            let file = buffer.file().cloned()?;
                            let project_path = ProjectPath::from_file(file.as_ref(), cx);
                            let snapshot = buffer.snapshot();
                            let points: Vec<Point> = ranges
                                .iter()
                                .map(|range| range.start.to_point(&snapshot.text))
                                .collect();
                            Some((project_path, points))
                        });
                        let Some((project_path, points)) = hit.log_err().flatten() else {
                            continue;
                        };
                        let file_name = project_path
                            .path
                            .file_name()
                            .unwrap_or(project_path.path.as_unix_str())
                            .to_string();
                        let detail = project_path.path.display(PathStyle::local()).to_string();
                        for point in points {
                            if items.len() == 50 {
                                break;
                            }
                            let id = format!(
                                "text:{}:{}:{}:{}",
                                project_path.worktree_id.to_usize(),
                                point.row,
                                point.column,
                                project_path.path.as_unix_str()
                            );
                            items.push(
                                MoonBarItem::new(id, format!("{file_name}:{}", point.row + 1))
                                    .with_detail(detail.clone())
                                    .with_group(TEXT_GROUP),
                            );
                        }
                    }
                }
            }
            drop(task_handle);
            items
        })
    }

    fn confirm(&self, item: &MoonBarItem, kind: ConfirmKind, window: &mut Window, cx: &mut App) {
        let Some((worktree_id, row, column, path)) = parse_text_id(&item.id) else {
            return;
        };
        let Some(project_path) = project_path_from_unix(worktree_id, path) else {
            return;
        };
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        let opened = workspace.update(cx, |workspace, cx| {
            let pane = if kind == ConfirmKind::Secondary {
                Some(workspace.adjacent_pane(window, cx).downgrade())
            } else {
                None
            };
            workspace.open_path(project_path, pane, true, window, cx)
        });
        window
            .spawn(cx, async move |cx| {
                if opened.await.log_err().is_none() {
                    return;
                }
                cx.update(|window, cx| {
                    jump_in_active_editor(row, column, window, cx);
                })
                .log_err();
            })
            .detach();
    }
}

fn parse_text_id(id: &str) -> Option<(usize, u32, u32, &str)> {
    let rest = id.strip_prefix("text:")?;
    let mut parts = rest.splitn(4, ':');
    let worktree_id = parts.next()?.parse().ok()?;
    let row = parts.next()?.parse().ok()?;
    let column = parts.next()?.parse().ok()?;
    let path = parts.next()?;
    Some((worktree_id, row, column, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_rows_split_the_name_from_its_dimmed_directory() {
        assert_eq!(
            split_file_label("crates/client/tests/test_retry.rs", Some("test_retry.rs")),
            ("test_retry.rs", Some("crates/client/tests"))
        );
        assert_eq!(
            split_file_label("Cargo.toml", Some("Cargo.toml")),
            ("Cargo.toml", None)
        );
        assert_eq!(split_file_label("a\\b.rs", None), ("b.rs", Some("a")));
    }

    #[test]
    fn file_row_highlights_land_on_the_name_only() {
        let path = RelPath::from_unix_str("crates/client/retry.rs").expect("path");
        // "crates/client/" is 14 bytes; positions 0 and 15..19 hit "c" of crates and "etry".
        let item = file_item(3, path, PathStyle::Unix, &[0, 14, 15, 16, 17]);
        assert_eq!(item.label.as_ref(), "retry.rs");
        assert_eq!(item.detail.as_deref(), Some("crates/client"));
        assert_eq!(item.group.as_deref(), Some(FILES_GROUP));
        assert_eq!(item.label_highlights, vec![0..1, 1..2, 2..3, 3..4]);
        assert_eq!(item.id.as_ref(), "file:3:crates/client/retry.rs");
    }
}
