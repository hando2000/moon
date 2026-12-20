use crate::{
    EXCLUDE_PLACEHOLDER, INCLUDE_PLACEHOLDER, REPLACE_PLACEHOLDER, ReplaceAll, ReplaceNext,
    SearchOptions, ToggleCaseSensitive, ToggleIncludeIgnored, ToggleRegex, ToggleReplace,
    ToggleWholeWord,
    project_search::{
        ProjectSearch, ProjectSearchSettings, ProjectSearchView, QuerySeed, SearchActivity,
        SearchMode, SearchState, ToggleFilters, contains_uppercase, query_seed,
        split_glob_patterns,
    },
    search_bar::render_text_input,
    search_panel_scene::{
        self, ActionTarget, FileRowView, FilterChips, HeaderMode, MatchRowActions, MatchRowView,
        QueryFieldState, RecentQuery, SearchProgress,
    },
};
use anyhow::Result;
use collections::{HashMap, HashSet};
use editor::{
    Anchor, Editor, EditorEvent, EditorSettings, HighlightKey, SelectionEffects,
    actions::{Backtab, SelectAll, Tab},
    scroll::Autoscroll,
};
use fs::Fs;
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, KeyContext, ListAlignment, ListState, ParentElement,
    Pixels, Render, SharedString, Styled, Subscription, Task, WeakEntity, Window, actions, div,
    list, px,
};
use language::{Buffer, BufferId, BufferSnapshot, Point};
use menu::{Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use project::{Project, ProjectPath, search::SearchInputKind, search::SearchQuery};
use settings::{DockSide, IntoGpui, RegisterSetting, Settings, SettingsStore};
use std::{ops::Range, rc::Rc, sync::Arc, time::Duration};
use text::{Bias, ToPoint as _, TransactionId};
use ui::{IconName, prelude::*};
use util::paths::{PathMatcher, PathStyle};
use workspace::{
    DeploySearch, HideStatusItem, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    searchable::{SearchToken, SearchableItem as _},
};

actions!(
    search_panel,
    [
        /// Toggles focus on the search panel.
        ToggleFocus,
        /// Opens the current search results in an editor tab.
        OpenInEditor,
        /// Clears the search query and results.
        ClearResults,
        /// Runs the search again.
        RefreshResults,
        /// Collapses every file in the results.
        CollapseAllEntries,
        /// Expands every file in the results.
        ExpandAllEntries,
        /// Collapses the selected file.
        CollapseSelectedEntry,
        /// Expands the selected file.
        ExpandSelectedEntry,
        /// Stops the running search and keeps the results found so far.
        StopSearch,
        /// Searches the whole project again instead of one folder.
        ClearScope,
        /// Searches only the files open in editors.
        ToggleOpenFilesOnly,
        /// Opens the include and exclude filters.
        OpenFilters,
        /// Opens the next search result, even from the editor.
        NextMatch,
        /// Opens the previous search result, even from the editor.
        PreviousMatch,
        /// Undoes the last replacement made from the search panel.
        UndoReplace,
    ]
);

const SEARCH_PANEL_KEY: &str = "SearchPanel";
const SEARCH_ON_TYPE_DEBOUNCE: Duration = Duration::from_millis(250);
const LEFT_CONTEXT_CHARS: usize = 24;
const RIGHT_CONTEXT_CHARS: usize = 160;
const MAX_MATCH_CHARS: usize = 256;
const MATCH_LINE_BEFORE_WINDOW_BYTES: usize = 1024;
const RECENT_QUERY_LIMIT: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, RegisterSetting)]
pub struct SearchPanelSettings {
    pub button: bool,
    pub default_width: Pixels,
    pub dock: DockSide,
}

impl Settings for SearchPanelSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let panel = content.search_panel.as_ref().unwrap();
        Self {
            button: panel.button.unwrap(),
            default_width: panel.default_width.unwrap().into_gpui(),
            dock: panel.dock.unwrap(),
        }
    }
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<SearchPanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &NextMatch, window, cx| {
            step_through_matches(workspace, Direction::Next, window, cx);
        });
        workspace.register_action(|workspace, _: &PreviousMatch, window, cx| {
            step_through_matches(workspace, Direction::Previous, window, cx);
        });
        // The replace-all toast's Undo reaches the panel wherever focus is.
        workspace.register_action(|workspace, action: &UndoReplace, window, cx| {
            if let Some(panel) = workspace.panel::<SearchPanel>(cx) {
                panel.update(cx, |panel, cx| panel.undo_replace(action, window, cx));
            }
        });
    })
    .detach();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Next,
    Previous,
}

/// F4 / ⇧F4 walk the results from anywhere in the workspace while the panel holds results.
fn step_through_matches(
    workspace: &mut Workspace,
    direction: Direction,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(panel) = workspace
        .panel::<SearchPanel>(cx)
        .filter(|panel| !panel.read(cx).files.is_empty())
    else {
        cx.propagate();
        return;
    };
    // Opening the match updates the workspace, which is mid-update while this action runs.
    window.defer(cx, move |window, cx| {
        panel.update(cx, |panel, cx| {
            panel.step_match(direction, window, cx);
        });
    });
}

/// One replacement, undoable per buffer even after the results were searched again. The
/// buffers are held strongly: once the results are refreshed nothing else may keep them open.
struct ReplaceUndo {
    transactions: Vec<(Entity<Buffer>, TransactionId)>,
}

const REPLACE_UNDO_LIMIT: usize = 20;

pub struct SearchPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    focus_handle: FocusHandle,
    search: Entity<ProjectSearch>,
    highlighted_editors: Vec<WeakEntity<Editor>>,
    highlight_generation: usize,
    query_editor: Entity<Editor>,
    replacement_editor: Entity<Editor>,
    included_files_editor: Entity<Editor>,
    excluded_files_editor: Entity<Editor>,
    search_options: SearchOptions,
    replace_enabled: bool,
    filters_enabled: bool,
    open_files_only: bool,
    scope: Option<SharedString>,
    error: Option<SharedString>,
    files: Vec<FileResult>,
    entries: Vec<Entry>,
    collapsed_files: HashSet<BufferId>,
    selected_entry: Option<Entry>,
    list_state: ListState,
    debounced_search: Option<Task<()>>,
    pending_replace_all: bool,
    confirm_replace: Option<ReplaceSize>,
    replace_undo_stack: Vec<ReplaceUndo>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReplaceSize {
    matches: usize,
    files: usize,
}

struct FileResult {
    buffer_id: BufferId,
    project_path: ProjectPath,
    file_name: SharedString,
    directory: SharedString,
    matches: Vec<Range<Anchor>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    File(usize),
    Match { file: usize, index: usize },
}

struct MatchLine {
    row: u32,
    text: String,
    match_range: Range<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterReplace {
    RemoveReplacedMatches,
    SearchAgain,
}

impl SearchPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            Self::new(workspace, window, cx)
        })
    }

    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let weak_workspace = cx.entity().downgrade();
        cx.new(|cx| {
            let search =
                cx.new(|cx| ProjectSearch::new(project.clone(), weak_workspace.clone(), cx));
            let query_editor = single_line_editor(&ui_text::text!("Search"), window, cx);
            query_editor.update(cx, |editor, _| {
                editor.set_use_autoclose(false);
                editor.set_use_selection_highlight(false);
            });
            let replacement_editor = single_line_editor(
                &ui_text::SharedString::new_static(REPLACE_PLACEHOLDER),
                window,
                cx,
            );
            let included_files_editor = single_line_editor(
                &ui_text::SharedString::new_static(INCLUDE_PLACEHOLDER),
                window,
                cx,
            );
            let excluded_files_editor = single_line_editor(
                &ui_text::SharedString::new_static(EXCLUDE_PLACEHOLDER),
                window,
                cx,
            );

            let subscriptions = vec![
                cx.observe_in(&search, window, |this: &mut Self, _, window, cx| {
                    this.search_changed(window, cx)
                }),
                cx.subscribe(&query_editor, |this, _, event: &EditorEvent, cx| {
                    this.query_edited(event, cx)
                }),
                cx.subscribe(&replacement_editor, |_, _, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::Edited { .. }) {
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &included_files_editor,
                    |this, _, event: &EditorEvent, cx| this.filter_edited(event, cx),
                ),
                cx.subscribe(
                    &excluded_files_editor,
                    |this, _, event: &EditorEvent, cx| this.filter_edited(event, cx),
                ),
                cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            ];

            Self {
                workspace: weak_workspace,
                fs: project.read(cx).fs().clone(),
                project,
                focus_handle: cx.focus_handle(),
                search,
                highlighted_editors: Vec::new(),
                highlight_generation: 0,
                query_editor,
                replacement_editor,
                included_files_editor,
                excluded_files_editor,
                search_options: SearchOptions::from_settings(
                    &EditorSettings::get_global(cx).search,
                ),
                replace_enabled: false,
                filters_enabled: false,
                open_files_only: false,
                scope: None,
                error: None,
                files: Vec::new(),
                entries: Vec::new(),
                collapsed_files: HashSet::default(),
                selected_entry: None,
                list_state: ListState::new(0, ListAlignment::Top, px(200.)),
                debounced_search: None,
                pending_replace_all: false,
                confirm_replace: None,
                replace_undo_stack: Vec::new(),
                _subscriptions: subscriptions,
            }
        })
    }

    pub fn deploy(
        workspace: &mut Workspace,
        action: &DeploySearch,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let query_seed = query_seed(workspace, window, cx);
        let Some(panel) = workspace.focus_panel::<SearchPanel>(window, cx) else {
            return;
        };
        panel.update(cx, |panel, cx| {
            panel.apply_deploy(action, query_seed, window, cx);
        });
    }

    /// "Find in folder…": searches one folder, shown as a removable chip above the query.
    pub fn deploy_in_directory(
        workspace: &mut Workspace,
        directory: String,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let Some(panel) = workspace.focus_panel::<SearchPanel>(window, cx) else {
            return;
        };
        panel.update(cx, |panel, cx| {
            panel.scope = Some(directory)
                .filter(|directory| !directory.is_empty())
                .map(SharedString::from);
            panel.focus_query_editor(window, cx);
            if !panel.query_text(cx).is_empty() {
                panel.search(SearchMode::Manual, cx);
            }
            cx.notify();
        });
    }

    fn apply_deploy(
        &mut self,
        action: &DeploySearch,
        query_seed: Option<QuerySeed>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_enabled |= action.replace_enabled;
        for (option, enabled) in [
            (SearchOptions::REGEX, action.regex),
            (SearchOptions::CASE_SENSITIVE, action.case_sensitive),
            (SearchOptions::WHOLE_WORD, action.whole_word),
            (SearchOptions::INCLUDE_IGNORED, action.include_ignored),
        ] {
            if let Some(enabled) = enabled {
                self.search_options.set(option, enabled);
            }
        }
        if let Some(included_files) = action.included_files.as_deref() {
            self.included_files_editor
                .update(cx, |editor, cx| editor.set_text(included_files, window, cx));
            self.filters_enabled = true;
        }
        if let Some(excluded_files) = action.excluded_files.as_deref() {
            self.excluded_files_editor
                .update(cx, |editor, cx| editor.set_text(excluded_files, window, cx));
            self.filters_enabled = true;
        }
        let query = action
            .query
            .clone()
            .filter(|query| !query.is_empty())
            .or_else(|| {
                query_seed
                    .map(|seed| seed.into_query(self.search_options.contains(SearchOptions::REGEX)))
            });
        if let Some(query) = query {
            self.query_editor
                .update(cx, |editor, cx| editor.set_text(query, window, cx));
            self.search(SearchMode::OnType, cx);
        }
        self.focus_query_editor(window, cx);
        cx.notify();
    }

    fn focus_query_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query_editor.update(cx, |editor, cx| {
            editor.select_all(&SelectAll, window, cx);
        });
        window.focus(&self.query_editor.focus_handle(cx), cx);
    }

    fn query_text(&self, cx: &App) -> String {
        self.query_editor.read(cx).text(cx)
    }

    fn query_edited(&mut self, event: &EditorEvent, cx: &mut Context<Self>) {
        if !matches!(event, EditorEvent::Edited { .. }) {
            return;
        }
        let settings = EditorSettings::get_global(cx);
        if settings.use_smartcase_search {
            let query = self.query_text(cx);
            if !query.is_empty()
                && self.search_options.contains(SearchOptions::CASE_SENSITIVE)
                    != contains_uppercase(&query)
            {
                self.search_options.toggle(SearchOptions::CASE_SENSITIVE);
            }
        }
        if settings.search.search_on_type {
            self.schedule_search(cx);
        }
        cx.notify();
    }

    fn filter_edited(&mut self, event: &EditorEvent, cx: &mut Context<Self>) {
        if matches!(event, EditorEvent::Edited { .. })
            && self.filters_enabled
            && EditorSettings::get_global(cx).search.search_on_type
            && !self.query_text(cx).is_empty()
        {
            self.schedule_search(cx);
        }
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        self.debounced_search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(SEARCH_ON_TYPE_DEBOUNCE)
                .await;
            this.update(cx, |this, cx| this.search(SearchMode::OnType, cx))
                .ok();
        }));
    }

    fn search(&mut self, mode: SearchMode, cx: &mut Context<Self>) {
        self.debounced_search = None;
        self.clear_match_highlights(cx);
        if self.query_text(cx).is_empty() {
            self.error = None;
            self.pending_replace_all = false;
            self.search.update(cx, |search, cx| search.clear(cx));
            cx.notify();
            return;
        }
        match self.build_query(cx) {
            Ok(query) => {
                self.error = None;
                self.search
                    .update(cx, |search, cx| search.search(query, mode, false, cx));
            }
            Err(error) => {
                let message = if self.search_options.contains(SearchOptions::REGEX) {
                    search_panel_scene::describe_regex_error(
                        &self.query_text(cx),
                        &error.to_string(),
                    )
                } else {
                    error.to_string()
                };
                self.error = Some(message.into());
                self.pending_replace_all = false;
                self.confirm_replace = None;
            }
        }
        cx.notify();
    }

    fn build_query(&self, cx: &App) -> Result<SearchQuery> {
        let project = self.project.read(cx);
        let path_style = project.path_style(cx);
        let (include_patterns, excluded_files) = if self.filters_enabled {
            (
                glob_patterns(&self.included_files_editor.read(cx).text(cx)),
                parse_path_matches(&self.excluded_files_editor.read(cx).text(cx), path_style)?,
            )
        } else {
            (Vec::new(), PathMatcher::default())
        };
        let include_patterns =
            search_panel_scene::scoped_include_patterns(self.scope.as_deref(), &include_patterns);
        let included_files = PathMatcher::new(&include_patterns, path_style)?;
        let match_full_paths = project.visible_worktrees(cx).count() > 1;
        let open_buffers = self.open_files_only.then(|| self.open_buffers(cx));
        self.search_options.build_query(
            self.query_text(cx),
            included_files,
            excluded_files,
            match_full_paths,
            open_buffers,
        )
    }

    fn open_buffers(&self, cx: &App) -> Vec<Entity<Buffer>> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Vec::new();
        };
        workspace
            .read(cx)
            .items_of_type::<Editor>(cx)
            .filter_map(|editor| editor.read(cx).buffer().read(cx).as_singleton())
            .collect()
    }

    /// Include patterns, exclude patterns and chips that differ from the defaults; shown on the
    /// chevron while the filters are closed.
    fn active_filter_count(&self, cx: &App) -> usize {
        let has_text = |editor: &Entity<Editor>| !editor.read(cx).text(cx).trim().is_empty();
        let mut count = 0;
        if self.filters_enabled {
            count += usize::from(has_text(&self.included_files_editor));
            count += usize::from(has_text(&self.excluded_files_editor));
        }
        count += usize::from(self.open_files_only);
        count += usize::from(self.search_options.contains(SearchOptions::INCLUDE_IGNORED));
        count
    }

    fn search_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rebuild_results(cx);
        if self.pending_replace_all && self.search.read(cx).pending_search.is_none() {
            self.pending_replace_all = false;
            self.replace_all(&ReplaceAll, window, cx);
        }
        cx.notify();
    }

    fn rebuild_results(&mut self, cx: &App) {
        let search = self.search.read(cx);
        let snapshot = search.excerpts.read(cx).snapshot(cx);
        let project = self.project.read(cx);
        let path_style = project.path_style(cx);
        let show_worktree_root = project.visible_worktrees(cx).count() > 1;
        let mut files: Vec<FileResult> = Vec::new();
        let mut file_indices: HashMap<BufferId, usize> = HashMap::default();
        for range in &search.match_ranges {
            let Some(buffer_id) = range.start.buffer_id() else {
                continue;
            };
            let file_index = match file_indices.get(&buffer_id) {
                Some(index) => *index,
                None => {
                    let Some(file) = snapshot
                        .buffer_for_id(buffer_id)
                        .and_then(|buffer| project::File::from_dyn(buffer.file()))
                    else {
                        continue;
                    };
                    let mut directory = file
                        .path
                        .parent()
                        .map(|parent| parent.display(path_style).into_owned())
                        .unwrap_or_default();
                    if show_worktree_root {
                        let root_name = file.worktree.read(cx).root_name_str();
                        directory = if directory.is_empty() {
                            root_name.to_string()
                        } else {
                            format!("{root_name}{}{directory}", path_style.primary_separator())
                        };
                    }
                    files.push(FileResult {
                        buffer_id,
                        project_path: ProjectPath {
                            worktree_id: file.worktree_id(cx),
                            path: file.path.clone(),
                        },
                        file_name: file.path.file_name().unwrap_or_default().to_string().into(),
                        directory: directory.into(),
                        matches: Vec::new(),
                    });
                    let index = files.len() - 1;
                    file_indices.insert(buffer_id, index);
                    index
                }
            };
            if let Some(file) = files.get_mut(file_index) {
                file.matches.push(range.clone());
            }
        }
        self.files = files;
        self.rebuild_entries();
    }

    fn rebuild_entries(&mut self) {
        let previous_entries = std::mem::take(&mut self.entries);
        let mut entries = Vec::new();
        for (file_index, file) in self.files.iter().enumerate() {
            entries.push(Entry::File(file_index));
            if !self.collapsed_files.contains(&file.buffer_id) {
                entries.extend((0..file.matches.len()).map(|index| Entry::Match {
                    file: file_index,
                    index,
                }));
            }
        }
        // Splicing only what changed keeps the scroll position while results stream in.
        let unchanged = previous_entries
            .iter()
            .zip(&entries)
            .take_while(|(previous, current)| previous == current)
            .count();
        if self.list_state.item_count() != previous_entries.len() {
            self.list_state.reset(entries.len());
        } else if unchanged < previous_entries.len() || unchanged < entries.len() {
            self.list_state
                .splice(unchanged..previous_entries.len(), entries.len() - unchanged);
        }
        self.entries = entries;
        if let Some(selected) = self.selected_entry
            && !self.entries.contains(&selected)
        {
            self.selected_entry = None;
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected_entry?;
        self.entries.iter().position(|entry| *entry == selected)
    }

    fn match_count(&self) -> usize {
        self.files.iter().map(|file| file.matches.len()).sum()
    }

    fn select_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(index).copied() else {
            return;
        };
        if !self.focus_handle.is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }
        self.selected_entry = Some(entry);
        self.list_state.scroll_to_reveal_item(index);
        if let Entry::Match { file, index } = entry {
            self.open_match(file, index, false, true, window, cx);
        }
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            cx.propagate();
            return;
        }
        let index = match self.selected_index() {
            Some(index) if self.focus_handle.is_focused(window) => {
                (index + 1).min(self.entries.len() - 1)
            }
            Some(index) => index,
            None => 0,
        };
        self.select_index(index, window, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            cx.propagate();
            return;
        }
        let index = match self.selected_index() {
            Some(index) if self.focus_handle.is_focused(window) => index.saturating_sub(1),
            Some(index) => index,
            None => 0,
        };
        self.select_index(index, window, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() || !self.focus_handle.is_focused(window) {
            cx.propagate();
            return;
        }
        self.select_index(0, window, cx);
    }

    fn select_last(&mut self, _: &SelectLast, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() || !self.focus_handle.is_focused(window) {
            cx.propagate();
            return;
        }
        self.select_index(self.entries.len() - 1, window, cx);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_replace.take().is_some() {
            self.replace_all_now(window, cx);
            return;
        }
        if self.focus_handle.is_focused(window) {
            match self.selected_entry {
                Some(Entry::File(file)) => self.toggle_file(file, cx),
                // SearchPanel card: ↵ opens a preview tab at the line and focus stays here.
                Some(Entry::Match { file, index }) => {
                    self.open_match(file, index, false, true, window, cx)
                }
                None => cx.propagate(),
            }
        } else {
            self.search(SearchMode::Manual, cx);
        }
    }

    /// Esc closes the replace dialog, then stops a running search, then leaves the panel.
    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_replace.take().is_some() {
            self.focus_query_editor(window, cx);
            cx.notify();
        } else if self.search.read(cx).pending_search.is_some() {
            self.stop_search(&StopSearch, window, cx);
        } else if self.focus_handle.is_focused(window) {
            self.focus_query_editor(window, cx);
        } else {
            cx.propagate();
        }
    }

    /// Esc in the query: the first press stops a running search, the next returns to the editor.
    fn stop_search(&mut self, _: &StopSearch, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_replace.take().is_some() {
            cx.notify();
            return;
        }
        if self.debounced_search.is_none() && self.search.read(cx).pending_search.is_none() {
            if let Some(workspace) = self.workspace.upgrade() {
                let pane = workspace.read(cx).active_pane().clone();
                window.focus(&pane.focus_handle(cx), cx);
            }
            return;
        }
        self.debounced_search = None;
        self.pending_replace_all = false;
        self.search.update(cx, |search, cx| search.stop(cx));
        cx.notify();
    }

    fn clear_scope(&mut self, _: &ClearScope, window: &mut Window, cx: &mut Context<Self>) {
        self.scope = None;
        self.focus_query_editor(window, cx);
        if !self.query_text(cx).is_empty() {
            self.search(SearchMode::Manual, cx);
        }
        cx.notify();
    }

    fn toggle_open_files_only(
        &mut self,
        _: &ToggleOpenFilesOnly,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_files_only = !self.open_files_only;
        if !self.query_text(cx).is_empty() {
            self.search(SearchMode::Manual, cx);
        }
        cx.notify();
    }

    fn open_filters(&mut self, _: &OpenFilters, window: &mut Window, cx: &mut Context<Self>) {
        if !self.filters_enabled {
            self.toggle_filters(&ToggleFilters, window, cx);
        }
        window.focus(&self.included_files_editor.focus_handle(cx), cx);
    }

    fn select_recent_query(
        &mut self,
        query: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.query_editor
            .update(cx, |editor, cx| editor.set_text(query.as_ref(), window, cx));
        self.search(SearchMode::Manual, cx);
    }

    fn recent_queries(&self, cx: &App) -> Vec<RecentQuery> {
        let history = self.project.read(cx).search_history(SearchInputKind::Query);
        let mut recent: Vec<RecentQuery> = Vec::new();
        for query in history.iter() {
            if recent.len() == RECENT_QUERY_LIMIT {
                break;
            }
            if recent
                .iter()
                .any(|existing| existing.query.as_ref() == query)
            {
                continue;
            }
            recent.push(RecentQuery {
                query: SharedString::from(query.to_string()),
                hint: None,
            });
        }
        recent
    }

    /// Moves the selection to the next or previous match, across files, and opens it.
    fn step_match(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let all_matches: Vec<(usize, usize)> = self
            .files
            .iter()
            .enumerate()
            .flat_map(|(file, result)| (0..result.matches.len()).map(move |index| (file, index)))
            .collect();
        if all_matches.is_empty() {
            return false;
        }
        let current = match self.selected_entry {
            Some(Entry::Match { file, index }) => all_matches
                .iter()
                .position(|candidate| *candidate == (file, index)),
            _ => None,
        };
        let next = match (current, direction) {
            (None, Direction::Next) => 0,
            (None, Direction::Previous) => all_matches.len() - 1,
            (Some(current), Direction::Next) => (current + 1) % all_matches.len(),
            (Some(current), Direction::Previous) => {
                (current + all_matches.len() - 1) % all_matches.len()
            }
        };
        let Some((file, index)) = all_matches.get(next).copied() else {
            return false;
        };
        if let Some(buffer_id) = self.files.get(file).map(|file| file.buffer_id)
            && self.collapsed_files.remove(&buffer_id)
        {
            self.rebuild_entries();
        }
        let entry = Entry::Match { file, index };
        if let Some(position) = self
            .entries
            .iter()
            .position(|candidate| *candidate == entry)
        {
            self.list_state.scroll_to_reveal_item(position);
        }
        self.open_match(file, index, false, true, window, cx);
        true
    }

    fn dismiss_match(&mut self, file_index: usize, match_index: usize, cx: &mut Context<Self>) {
        let Some(range) = self
            .files
            .get(file_index)
            .and_then(|file| file.matches.get(match_index))
            .cloned()
        else {
            return;
        };
        self.clear_match_highlights(cx);
        self.search.update(cx, |search, cx| {
            search.match_ranges.retain(|candidate| *candidate != range);
            cx.notify();
        });
    }

    fn tab(&mut self, _: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_field(1, window, cx);
    }

    fn backtab(&mut self, _: &Backtab, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_field(-1, window, cx);
    }

    fn cycle_field(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        let mut handles = vec![self.query_editor.focus_handle(cx)];
        if self.replace_enabled {
            handles.push(self.replacement_editor.focus_handle(cx));
        }
        if self.filters_enabled {
            handles.push(self.included_files_editor.focus_handle(cx));
            handles.push(self.excluded_files_editor.focus_handle(cx));
        }
        if !self.entries.is_empty() {
            handles.push(self.focus_handle.clone());
        }
        let Some(current) = handles.iter().position(|handle| handle.is_focused(window)) else {
            cx.propagate();
            return;
        };
        let next = (current as isize + direction).rem_euclid(handles.len() as isize) as usize;
        if let Some(handle) = handles.get(next) {
            window.focus(handle, cx);
        }
        if next == handles.len() - 1 && !self.entries.is_empty() && self.selected_entry.is_none() {
            self.selected_entry = self.entries.first().copied();
        }
        cx.notify();
    }

    fn toggle_file(&mut self, file_index: usize, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(file_index) else {
            return;
        };
        if !self.collapsed_files.remove(&file.buffer_id) {
            self.collapsed_files.insert(file.buffer_id);
        }
        self.selected_entry = Some(Entry::File(file_index));
        self.rebuild_entries();
        cx.notify();
    }

    fn set_file_collapsed(&mut self, file_index: usize, collapsed: bool, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(file_index) else {
            return;
        };
        if collapsed {
            self.collapsed_files.insert(file.buffer_id);
        } else {
            self.collapsed_files.remove(&file.buffer_id);
        }
        self.selected_entry = Some(Entry::File(file_index));
        self.rebuild_entries();
        cx.notify();
    }

    fn collapse_selected_entry(
        &mut self,
        _: &CollapseSelectedEntry,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.selected_entry {
            Some(Entry::File(file)) => self.set_file_collapsed(file, true, cx),
            Some(Entry::Match { file, .. }) => {
                self.selected_entry = Some(Entry::File(file));
                cx.notify();
            }
            None => {}
        }
    }

    fn expand_selected_entry(
        &mut self,
        _: &ExpandSelectedEntry,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(Entry::File(file)) = self.selected_entry {
            self.set_file_collapsed(file, false, cx);
        }
    }

    fn collapse_all_entries(
        &mut self,
        _: &CollapseAllEntries,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.collapsed_files
            .extend(self.files.iter().map(|file| file.buffer_id));
        self.rebuild_entries();
        cx.notify();
    }

    fn expand_all_entries(&mut self, _: &ExpandAllEntries, _: &mut Window, cx: &mut Context<Self>) {
        self.collapsed_files.clear();
        self.rebuild_entries();
        cx.notify();
    }

    fn clear_results(&mut self, _: &ClearResults, window: &mut Window, cx: &mut Context<Self>) {
        self.query_editor
            .update(cx, |editor, cx| editor.set_text("", window, cx));
        self.collapsed_files.clear();
        self.selected_entry = None;
        self.search(SearchMode::Manual, cx);
        self.focus_query_editor(window, cx);
    }

    fn refresh_results(&mut self, _: &RefreshResults, _: &mut Window, cx: &mut Context<Self>) {
        self.search(SearchMode::Refresh, cx);
    }

    pub(crate) fn toggle_search_option(&mut self, option: SearchOptions, cx: &mut Context<Self>) {
        self.search_options.toggle(option);
        if !self.query_text(cx).is_empty() {
            self.search(SearchMode::Manual, cx);
        }
        cx.notify();
    }

    fn toggle_replace(&mut self, _: &ToggleReplace, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_enabled = !self.replace_enabled;
        if self.replace_enabled {
            window.focus(&self.replacement_editor.focus_handle(cx), cx);
        } else if self.replacement_editor.focus_handle(cx).is_focused(window) {
            self.focus_query_editor(window, cx);
        }
        cx.notify();
    }

    fn toggle_filters(&mut self, _: &ToggleFilters, window: &mut Window, cx: &mut Context<Self>) {
        self.filters_enabled = !self.filters_enabled;
        if !self.filters_enabled
            && (self
                .included_files_editor
                .focus_handle(cx)
                .is_focused(window)
                || self
                    .excluded_files_editor
                    .focus_handle(cx)
                    .is_focused(window))
        {
            self.focus_query_editor(window, cx);
        }
        if !self.query_text(cx).is_empty() {
            self.search(SearchMode::Manual, cx);
        }
        cx.notify();
    }

    fn replace_all(&mut self, _: &ReplaceAll, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.read(cx).pending_search.is_some() {
            self.pending_replace_all = true;
            return;
        }
        let query_text = self.query_text(cx);
        if self.search.read(cx).last_search_query_text() != Some(query_text.as_str()) {
            self.search(SearchMode::Manual, cx);
            self.pending_replace_all = self.search.read(cx).pending_search.is_some();
            return;
        }
        if self.files.is_empty() {
            return;
        }
        if search_panel_scene::replace_needs_confirmation(self.files.len()) {
            self.confirm_replace = Some(ReplaceSize {
                matches: self.match_count(),
                files: self.files.len(),
            });
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }
        self.replace_all_now(window, cx);
    }

    fn replace_all_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let size = ReplaceSize {
            matches: self.match_count(),
            files: self.files.len(),
        };
        let match_ranges = self.search.read(cx).match_ranges.clone();
        if !self.replace_matches(match_ranges, AfterReplace::SearchAgain, window, cx) {
            return;
        }
        // WorkspaceFlows #2: the toast offers Undo for 8s, the toast stack's time for a notice
        // with an action.
        let mut notice = workspace_spi::Notice {
            source: workspace_spi::NoticeSource::Moon,
            kind: workspace_spi::NoticeKind::Info,
            title: search_panel_scene::replaced_toast_text(size.matches, size.files).into(),
            body: None,
            actions: Default::default(),
            dedupe_key: Some("search_panel.replace_all".into()),
            target: None,
            created_at: std::time::Instant::now(),
        };
        notice.actions.push(workspace_spi::NoticeAction {
            label: ui_text::text!("Undo"),
            action: Box::new(UndoReplace),
            style: workspace_spi::NoticeActionStyle::PrimaryHuman,
            keybinding_context: None,
        });
        workspace_spi::post_notice(cx, notice);
        cx.notify();
    }

    fn undo_replace(&mut self, _: &UndoReplace, _: &mut Window, cx: &mut Context<Self>) {
        let Some(undo) = self.replace_undo_stack.pop() else {
            cx.propagate();
            return;
        };
        let mut buffers = HashSet::default();
        for (buffer, transaction_id) in undo.transactions {
            let undone =
                buffer.update(cx, |buffer, cx| buffer.undo_transaction(transaction_id, cx));
            if undone {
                buffers.insert(buffer);
            }
        }
        let save = self
            .project
            .update(cx, |project, cx| project.save_buffers(buffers, cx));
        cx.spawn(async move |this, cx| {
            save.await?;
            this.update(cx, |this, cx| this.search(SearchMode::Refresh, cx))?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn replace_next(&mut self, _: &ReplaceNext, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected_entry {
            Some(Entry::Match { file, index }) => self.replace_match(file, index, window, cx),
            Some(Entry::File(file)) => self.replace_file(file, window, cx),
            None => {}
        }
    }

    fn replace_match(
        &mut self,
        file_index: usize,
        match_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(range) = self
            .files
            .get(file_index)
            .and_then(|file| file.matches.get(match_index))
            .cloned()
        else {
            return;
        };
        self.replace_matches(vec![range], AfterReplace::RemoveReplacedMatches, window, cx);
    }

    fn replace_file(&mut self, file_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ranges) = self.files.get(file_index).map(|file| file.matches.clone()) else {
            return;
        };
        self.replace_matches(ranges, AfterReplace::RemoveReplacedMatches, window, cx);
    }

    /// Applies the replacement to the underlying buffers, then saves the ones
    /// that were clean before the edit so the change lands on disk like it does
    /// in VS Code. Buffers that already had unsaved edits stay unsaved.
    /// Returns whether anything was replaced.
    fn replace_matches(
        &mut self,
        ranges: Vec<Range<Anchor>>,
        after_replace: AfterReplace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if ranges.is_empty() {
            return false;
        }
        let search_again = after_replace == AfterReplace::SearchAgain
            || self.search.read(cx).pending_search.is_some();
        let Some(query) = self.search.read(cx).active_query.clone() else {
            return false;
        };
        let query = query.with_replacement(self.replacement_editor.read(cx).text(cx));
        let excerpts = self.search.read(cx).excerpts.clone();
        let clean_buffers: HashSet<Entity<Buffer>> = ranges
            .iter()
            .filter_map(|range| excerpts.read(cx).buffer(range.start.buffer_id()?))
            .filter(|buffer| !buffer.read(cx).is_dirty())
            .collect();
        let touched_buffers: Vec<Entity<Buffer>> = ranges
            .iter()
            .filter_map(|range| excerpts.read(cx).buffer(range.start.buffer_id()?))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        // Finalizing keeps the replacement out of the user's last typing group, so Undo
        // reverts exactly this replacement.
        for buffer in &touched_buffers {
            buffer.update(cx, |buffer, _| {
                buffer.finalize_last_transaction();
            });
        }
        let last_transactions: Vec<Option<TransactionId>> = touched_buffers
            .iter()
            .map(|buffer| last_transaction_id(buffer, cx))
            .collect();
        let replace_editor = cx.new(|cx| Editor::for_multibuffer(excerpts, None, window, cx));
        replace_editor.update(cx, |editor, cx| {
            editor.replace_all(
                &mut ranges.iter(),
                &query,
                SearchToken::default(),
                window,
                cx,
            );
        });
        let transactions: Vec<(Entity<Buffer>, TransactionId)> = touched_buffers
            .iter()
            .zip(last_transactions)
            .filter_map(|(buffer, before)| {
                let after = last_transaction_id(buffer, cx)?;
                (Some(after) != before).then(|| (buffer.clone(), after))
            })
            .collect();
        for buffer in &touched_buffers {
            buffer.update(cx, |buffer, _| {
                buffer.finalize_last_transaction();
            });
        }
        if transactions.is_empty() {
            return false;
        }
        if self.replace_undo_stack.len() == REPLACE_UNDO_LIMIT {
            self.replace_undo_stack.remove(0);
        }
        self.replace_undo_stack.push(ReplaceUndo { transactions });
        let save = self
            .project
            .update(cx, |project, cx| project.save_buffers(clean_buffers, cx));
        if !search_again {
            self.clear_match_highlights(cx);
            self.search.update(cx, |search, cx| {
                let replaced_ranges: HashSet<&Range<Anchor>> = ranges.iter().collect();
                search
                    .match_ranges
                    .retain(|range| !replaced_ranges.contains(range));
                cx.notify();
            });
        }
        cx.spawn(async move |this, cx| {
            save.await?;
            if search_again {
                this.update(cx, |this, cx| this.search(SearchMode::Refresh, cx))?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
        true
    }

    fn open_in_editor(&mut self, _: &OpenInEditor, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let search = self.search.update(cx, |search, cx| search.clone(cx));
        let settings = ProjectSearchSettings {
            search_options: self.search_options,
            filters_enabled: self.filters_enabled,
        };
        let included_files = self.included_files_editor.read(cx).text(cx);
        let excluded_files = self.excluded_files_editor.read(cx).text(cx);
        workspace.update(cx, |workspace, cx| {
            ProjectSearchView::open_in_pane(
                workspace,
                search,
                settings,
                included_files,
                excluded_files,
                window,
                cx,
            );
        });
    }

    fn clear_match_highlights(&mut self, cx: &mut Context<Self>) {
        self.highlight_generation += 1;
        for editor in self.highlighted_editors.drain(..) {
            editor
                .update(cx, |editor, cx| {
                    editor.clear_background_highlights(HighlightKey::SearchPanelMatches, cx);
                })
                .ok();
        }
    }

    fn open_match(
        &mut self,
        file_index: usize,
        match_index: usize,
        focus_editor: bool,
        allow_preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(file_index) else {
            return;
        };
        let snapshot = self.search.read(cx).excerpts.read(cx).snapshot(cx);
        let Some(buffer) = snapshot.buffer_for_id(file.buffer_id) else {
            return;
        };
        let match_ranges = file
            .matches
            .iter()
            .map(|range| range.start.text_anchor_in(buffer)..range.end.text_anchor_in(buffer))
            .collect::<Vec<_>>();
        if match_index >= match_ranges.len() {
            return;
        }
        let highlight_generation = self.highlight_generation;
        let project_path = file.project_path.clone();
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        self.selected_entry = Some(Entry::Match {
            file: file_index,
            index: match_index,
        });
        let open = workspace.update(cx, |workspace, cx| {
            workspace.open_path_preview(
                project_path,
                None,
                focus_editor,
                allow_preview,
                true,
                window,
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let item = open.await?;
            let highlight_is_current = this.read_with(cx, |this, _| {
                this.highlight_generation == highlight_generation
            })?;
            let highlighted_editor = cx.update(|window, cx| {
                let editor = item.act_as::<Editor>(cx)?;
                let highlighted = editor.update(cx, |editor, cx| {
                    let snapshot = editor.buffer().read(cx).snapshot(cx);
                    let editor_match_ranges = match_ranges
                        .iter()
                        .map(|range| snapshot.anchor_range_in_buffer(range.clone()))
                        .collect::<Option<Vec<_>>>()?;
                    let active_range = editor_match_ranges.get(match_index)?.clone();
                    if highlight_is_current {
                        editor.highlight_background(
                            HighlightKey::SearchPanelMatches,
                            &editor_match_ranges,
                            move |index, theme| {
                                if *index == match_index {
                                    theme.colors().search_active_match_background
                                } else {
                                    theme.colors().search_match_background
                                }
                            },
                            cx,
                        );
                    }
                    // SearchPanel card: the opened match flashes Selene once, for 400ms.
                    editor.highlight_background(
                        HighlightKey::SearchPanelFlash,
                        std::slice::from_ref(&active_range),
                        |_, theme| theme.moon().accent_human.opacity(0.45),
                        cx,
                    );
                    editor.unfold_ranges(std::slice::from_ref(&active_range), false, true, cx);
                    let selection_range = editor.range_for_match(&active_range);
                    editor.change_selections(
                        SelectionEffects::scroll(Autoscroll::center()).from_search(true),
                        window,
                        cx,
                        |selections| selections.select_anchor_ranges([selection_range]),
                    );
                    Some(highlight_is_current)
                })?;
                highlighted.then_some(editor)
            })?;
            if let Some(editor) = highlighted_editor {
                this.update(cx, |this, _| {
                    if !this
                        .highlighted_editors
                        .iter()
                        .any(|highlighted| highlighted.entity_id() == editor.entity_id())
                    {
                        this.highlighted_editors.push(editor.downgrade());
                    }
                })?;
            }
            if let Some(editor) = cx.update(|_, cx| item.act_as::<Editor>(cx))? {
                cx.background_executor().timer(ui::MoonDuration::SLOW).await;
                editor.update(cx, |editor, cx| {
                    editor.clear_background_highlights(HighlightKey::SearchPanelFlash, cx);
                });
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
        cx.notify();
    }

    fn dispatch_context(&self, window: &Window) -> KeyContext {
        let mut context = KeyContext::new_with_defaults();
        context.add(SEARCH_PANEL_KEY);
        if self.focus_handle.is_focused(window) {
            context.add("menu");
        }
        context
    }

    fn search_progress(&self, cx: &App) -> SearchProgress {
        let search = self.search.read(cx);
        if search.pending_search.is_none() {
            return SearchProgress::Idle;
        }
        match search.search_state() {
            SearchState::Running {
                activity: SearchActivity::WaitingForScan,
                ..
            } => SearchProgress::WaitingForScan,
            _ => SearchProgress::Streaming,
        }
    }

    fn total_files(&self, cx: &App) -> usize {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).file_count())
            .sum()
    }

    fn render_input(&self, editor: &Entity<Editor>, cx: &Context<Self>) -> AnyElement {
        div()
            .w_full()
            .child(render_text_input(editor, None, cx))
            .into_any_element()
    }

    fn is_focused(&self, editor: &Entity<Editor>, window: &Window, cx: &App) -> bool {
        editor.focus_handle(cx).is_focused(window)
    }

    fn render_entry(&self, index: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let element = match self.entries.get(index).copied() {
            Some(Entry::File(file)) => self.render_file(file, window, cx),
            Some(Entry::Match { file, index }) => self.render_match(file, index, window, cx),
            None => None,
        };
        element.unwrap_or_else(|| div().into_any_element())
    }

    fn render_file(
        &self,
        file_index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let file = self.files.get(file_index)?;
        let view = FileRowView {
            file_name: file.file_name.clone(),
            directory: file.directory.clone(),
            icon: file_icons::FileIcons::get_icon(file.project_path.path.as_std_path(), cx),
            match_count: file.matches.len(),
            expanded: !self.collapsed_files.contains(&file.buffer_id),
        };
        let selected = self.selected_entry == Some(Entry::File(file_index));
        Some(
            search_panel_scene::file_row(
                ("search-panel-file", file_index),
                &view,
                selected,
                self.focus_handle.is_focused(window),
                cx,
            )
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_file(file_index, cx)),
            )
            .into_any_element(),
        )
    }

    fn render_match(
        &self,
        file_index: usize,
        match_index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let file = self.files.get(file_index)?;
        let range = file.matches.get(match_index)?;
        let search = self.search.read(cx);
        let snapshot = search.excerpts.read(cx).snapshot(cx);
        let buffer = snapshot.buffer_for_id(file.buffer_id)?;
        let line = match_line(buffer, range);
        let replacement = self
            .replace_enabled
            .then(|| self.replacement_editor.read(cx).text(cx))
            .filter(|replacement| !replacement.is_empty())
            .and_then(|replacement| {
                let query = search.active_query.clone()?.with_replacement(replacement);
                query
                    .replacement_for(&line.text, line.match_range.clone())
                    .map(|replacement| replacement.into_owned())
            });
        let row = MatchRowView {
            line_number: line.row + 1,
            text: line.text,
            match_range: line.match_range,
            replacement,
        };
        let entry = Entry::Match {
            file: file_index,
            index: match_index,
        };
        let on_replace: search_panel_scene::ClickHandler =
            Rc::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.replace_enabled {
                    this.replace_match(file_index, match_index, window, cx);
                } else {
                    this.selected_entry = Some(entry);
                    this.toggle_replace(&ToggleReplace, window, cx);
                }
            }));
        let on_dismiss: search_panel_scene::ClickHandler =
            Rc::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.dismiss_match(file_index, match_index, cx);
            }));
        Some(
            search_panel_scene::match_row(
                SharedString::from(format!("search-panel-match-{file_index}-{match_index}")),
                &row,
                self.selected_entry == Some(entry),
                self.focus_handle.is_focused(window),
                false,
                MatchRowActions {
                    on_replace: Some(on_replace),
                    on_dismiss: Some(on_dismiss),
                    always_visible: false,
                },
                window,
                cx,
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let focus_editor = event.click_count() > 1;
                if !this.focus_handle.is_focused(window) {
                    window.focus(&this.focus_handle, cx);
                }
                this.open_match(
                    file_index,
                    match_index,
                    focus_editor,
                    !focus_editor,
                    window,
                    cx,
                );
            }))
            .into_any_element(),
        )
    }

    fn render_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let target = ActionTarget::new(self.focus_handle.clone());
        let query = self.query_text(cx);
        let progress = self.search_progress(cx);
        let search_state = self.search.read(cx).search_state();
        let limit_reached = search_state.limit_reached();
        let has_results = !self.files.is_empty();
        let total_files = self.total_files(cx);
        let header_mode = if query.is_empty() && !has_results {
            HeaderMode::EmptyQuery
        } else if progress.is_running() {
            HeaderMode::Searching
        } else {
            HeaderMode::Results {
                all_collapsed: has_results
                    && self
                        .files
                        .iter()
                        .all(|file| self.collapsed_files.contains(&file.buffer_id)),
            }
        };
        let filter_count = if self.filters_enabled {
            0
        } else {
            self.active_filter_count(cx)
        };

        let mut sections: Vec<AnyElement> = vec![
            search_panel_scene::search_header(header_mode, self.filters_enabled, &target)
                .into_any_element(),
        ];
        if let Some(scope) = self.scope.clone() {
            sections.push(search_panel_scene::scope_chip(scope, &target, cx).into_any_element());
        }
        sections.push(
            search_panel_scene::query_row(
                self.render_input(&self.query_editor, cx),
                QueryFieldState {
                    focused: self.is_focused(&self.query_editor, window, cx),
                    error: self.error.is_some(),
                    loading: progress.is_running().then_some(None),
                },
                self.search_options,
                self.replace_enabled,
                filter_count,
                &target,
                cx,
            )
            .into_any_element(),
        );
        if self.replace_enabled {
            sections.push(
                search_panel_scene::replace_row(
                    self.render_input(&self.replacement_editor, cx),
                    self.is_focused(&self.replacement_editor, window, cx),
                    has_results,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
        }
        if self.filters_enabled {
            sections.push(
                search_panel_scene::filters_block(
                    self.render_input(&self.included_files_editor, cx),
                    self.is_focused(&self.included_files_editor, window, cx),
                    self.render_input(&self.excluded_files_editor, cx),
                    self.is_focused(&self.excluded_files_editor, window, cx),
                    FilterChips {
                        include_ignored: self
                            .search_options
                            .contains(SearchOptions::INCLUDE_IGNORED),
                        open_files_only: self.open_files_only,
                    },
                    &target,
                    cx,
                )
                .into_any_element(),
            );
        }
        if let Some(error) = self.error.clone() {
            sections.push(search_panel_scene::query_error(error, cx).into_any_element());
        }

        let mut body: Option<AnyElement> = None;
        let mut footer: Option<AnyElement> = None;
        if query.is_empty() && !has_results {
            let panel = cx.entity().downgrade();
            let on_select: Rc<dyn Fn(SharedString, &mut Window, &mut App)> =
                Rc::new(move |query, window, cx| {
                    panel
                        .update(cx, |panel, cx| panel.select_recent_query(query, window, cx))
                        .ok();
                });
            sections.push(
                search_panel_scene::empty_query_state(
                    total_files,
                    &self.recent_queries(cx),
                    Some(on_select),
                    cx,
                )
                .into_any_element(),
            );
        } else {
            if progress == SearchProgress::WaitingForScan {
                sections.push(search_panel_scene::index_banner(None).into_any_element());
            }
            if limit_reached && has_results {
                sections.push(search_panel_scene::too_many_banner(&target).into_any_element());
            }
            if !has_results
                && !progress.is_running()
                && self.error.is_none()
                && search_state.no_results_so_far()
            {
                sections.push(
                    search_panel_scene::no_results_state(
                        &query,
                        total_files,
                        self.search_options.contains(SearchOptions::INCLUDE_IGNORED),
                        &target,
                    )
                    .into_any_element(),
                );
            } else if has_results {
                let summary = search_panel_scene::results_summary(
                    self.match_count(),
                    self.files.len(),
                    progress,
                    limit_reached,
                    self.replace_enabled,
                );
                let results = v_flex()
                    .flex_1()
                    .min_h_0()
                    .when(self.error.is_some(), |this| this.opacity(0.4))
                    .child(search_panel_scene::meta_line(
                        summary.into(),
                        self.error.is_none(),
                        &target,
                        cx,
                    ))
                    .child(
                        list(
                            self.list_state.clone(),
                            cx.processor(|this, index: usize, window, cx| {
                                this.render_entry(index, window, cx)
                            }),
                        )
                        .flex_1()
                        .size_full(),
                    )
                    .when(self.replace_enabled, |this| {
                        this.child(search_panel_scene::replace_actions(true, &target, cx))
                    });
                body = Some(results.into_any_element());
            }
            footer = if progress.is_running() {
                Some(
                    search_panel_scene::searching_footer(None, total_files, &target)
                        .into_any_element(),
                )
            } else if has_results {
                Some(search_panel_scene::results_footer().into_any_element())
            } else {
                None
            };
        }

        search_panel_scene::panel_surface(cx)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .children(sections)
                    .children(body),
            )
            .children(footer)
            .when_some(self.confirm_replace, |this, size| {
                this.child(search_panel_scene::replace_confirm_dialog(
                    size.matches,
                    size.files,
                    &target,
                    cx,
                ))
            })
            .into_any_element()
    }
}

fn single_line_editor(placeholder: &str, window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = Editor::single_line(window, cx);
        editor.set_placeholder_text(placeholder, window, cx);
        editor
    })
}

fn last_transaction_id(buffer: &Entity<Buffer>, cx: &App) -> Option<TransactionId> {
    buffer
        .read(cx)
        .peek_undo_stack()
        .map(|entry| entry.transaction_id())
}

fn glob_patterns(text: &str) -> Vec<String> {
    split_glob_patterns(text)
        .into_iter()
        .map(str::trim)
        .filter(|pattern| !pattern.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_path_matches(text: &str, path_style: PathStyle) -> Result<PathMatcher> {
    Ok(PathMatcher::new(&glob_patterns(text), path_style)?)
}

fn match_line(buffer: &BufferSnapshot, range: &Range<Anchor>) -> MatchLine {
    let start = range.start.text_anchor_in(buffer).to_point(buffer);
    let end = range.end.text_anchor_in(buffer).to_point(buffer);
    match_line_between(buffer, start, end)
}

fn match_line_between(buffer: &text::BufferSnapshot, start: Point, end: Point) -> MatchLine {
    let row = start.row;
    let line_start = buffer.point_to_offset(Point::new(row, 0));
    let line_len = buffer.line_len(row) as usize;
    let match_start = (start.column as usize).min(line_len);
    let match_end = if end.row == row {
        (end.column as usize).clamp(match_start, line_len)
    } else {
        line_len
    };
    let read_columns = |columns: Range<usize>| {
        let start = buffer.clip_offset(line_start + columns.start, Bias::Left);
        let end = buffer.clip_offset(line_start + columns.end, Bias::Left);
        buffer.text_for_range(start..end).collect::<String>()
    };

    let before_window =
        read_columns(match_start.saturating_sub(MATCH_LINE_BEFORE_WINDOW_BYTES)..match_start);
    let before = before_window.trim_start();
    let before_chars = before.chars().count();
    let mut text = String::new();
    if before_chars > LEFT_CONTEXT_CHARS {
        text.push('…');
        text.push_str(split_at_char(before, before_chars - LEFT_CONTEXT_CHARS).1);
    } else {
        text.push_str(before);
    }

    let matched_window =
        read_columns(match_start..match_end.min(match_start + MAX_MATCH_CHARS * 4));
    let matched = split_at_char(&matched_window, MAX_MATCH_CHARS).0;
    let match_range = text.len()..text.len() + matched.len();
    text.push_str(matched);

    if match_start + matched.len() < match_end {
        text.push('…');
    } else {
        let after_window =
            read_columns(match_end..line_len.min(match_end + RIGHT_CONTEXT_CHARS * 4));
        let after = split_at_char(&after_window, RIGHT_CONTEXT_CHARS).0;
        text.push_str(after);
        if match_end + after.len() < line_len {
            text.push('…');
        }
    }
    MatchLine {
        row,
        text,
        match_range,
    }
}

fn split_at_char(text: &str, char_count: usize) -> (&str, &str) {
    let index = text
        .char_indices()
        .nth(char_count)
        .map_or(text.len(), |(index, _)| index);
    text.split_at(index)
}

impl EventEmitter<PanelEvent> for SearchPanel {}

impl Focusable for SearchPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SearchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("search-panel")
            .key_context(self.dispatch_context(window))
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::tab))
            .on_action(cx.listener(Self::backtab))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::collapse_selected_entry))
            .on_action(cx.listener(Self::expand_selected_entry))
            .on_action(cx.listener(Self::collapse_all_entries))
            .on_action(cx.listener(Self::expand_all_entries))
            .on_action(cx.listener(Self::clear_results))
            .on_action(cx.listener(Self::refresh_results))
            .on_action(cx.listener(Self::toggle_replace))
            .on_action(cx.listener(Self::toggle_filters))
            .on_action(cx.listener(Self::replace_all))
            .on_action(cx.listener(Self::replace_next))
            .on_action(cx.listener(Self::open_in_editor))
            .on_action(cx.listener(|this, _: &ToggleCaseSensitive, _, cx| {
                this.toggle_search_option(SearchOptions::CASE_SENSITIVE, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleWholeWord, _, cx| {
                this.toggle_search_option(SearchOptions::WHOLE_WORD, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleRegex, _, cx| {
                this.toggle_search_option(SearchOptions::REGEX, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleIncludeIgnored, _, cx| {
                this.toggle_search_option(SearchOptions::INCLUDE_IGNORED, cx)
            }))
            .on_action(cx.listener(Self::stop_search))
            .on_action(cx.listener(Self::clear_scope))
            .on_action(cx.listener(Self::toggle_open_files_only))
            .on_action(cx.listener(Self::open_filters))
            .on_action(cx.listener(Self::undo_replace))
            .on_action(cx.listener(|this, _: &NextMatch, window, cx| {
                this.step_match(Direction::Next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousMatch, window, cx| {
                this.step_match(Direction::Previous, window, cx);
            }))
            .child(self.render_panel(window, cx))
    }
}

impl Panel for SearchPanel {
    fn persistent_name() -> &'static str {
        "Search Panel"
    }

    fn panel_key() -> &'static str {
        SEARCH_PANEL_KEY
    }

    fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
        self.query_editor.focus_handle(cx)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if !active {
            self.clear_match_highlights(cx);
        }
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        match SearchPanelSettings::get_global(cx).dock {
            DockSide::Left => DockPosition::Left,
            DockSide::Right => DockPosition::Right,
        }
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
            let dock = match position {
                DockPosition::Left | DockPosition::Bottom => DockSide::Left,
                DockPosition::Right => DockSide::Right,
            };
            settings.search_panel.get_or_insert_default().dock = Some(dock);
        });
    }

    fn default_size(&self, _: &Window, cx: &App) -> Pixels {
        SearchPanelSettings::get_global(cx).default_width
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        SearchPanelSettings::get_global(cx)
            .button
            .then_some(IconName::ActivitySearch)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Search Panel")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        4
    }

    fn hide_button_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings.search_panel.get_or_insert_default().button = Some(false);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use project::FakeFs;
    use serde_json::json;
    use settings::SettingsStore;
    use std::path::PathBuf;
    use util::path;
    use workspace::{MultiWorkspace, OpenOptions};

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx);
        });
    }

    async fn setup(
        cx: &mut TestAppContext,
    ) -> (
        Arc<FakeFs>,
        Entity<Workspace>,
        Entity<SearchPanel>,
        VisualTestContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/dir"),
            json!({
                "one.rs": "const ONE: usize = 1;",
                "two.rs": "const TWO: usize = one::ONE + one::ONE;",
                "three.rs": "const THREE: usize = one::ONE + two::TWO;",
            }),
        )
        .await;
        let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let panel = workspace.update_in(&mut cx, |workspace, window, cx| {
            let panel = SearchPanel::new(workspace, window, cx);
            workspace.add_panel(panel.clone(), window, cx);
            panel
        });
        (fs, workspace, panel, cx)
    }

    fn file_names(panel: &SearchPanel) -> Vec<String> {
        panel
            .files
            .iter()
            .map(|file| file.file_name.to_string())
            .collect()
    }

    #[gpui::test]
    async fn test_search_groups_matches_by_file(cx: &mut TestAppContext) {
        let (_, _, panel, mut cx) = setup(cx).await;

        panel.update_in(&mut cx, |panel, window, cx| {
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("ONE", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();

        panel.read_with(&cx, |panel, _| {
            let mut names = file_names(panel);
            names.sort();
            assert_eq!(names, vec!["one.rs", "three.rs", "two.rs"]);
            assert_eq!(panel.match_count(), 7, "case-insensitive by default");
            assert_eq!(panel.entries.len(), 10);
        });

        panel.update_in(&mut cx, |panel, _, cx| {
            panel.toggle_file(0, cx);
        });
        panel.read_with(&cx, |panel, _| {
            let collapsed_matches = panel.files[0].matches.len();
            assert_eq!(panel.entries.len(), 10 - collapsed_matches);
        });

        panel.update_in(&mut cx, |panel, window, cx| {
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();
        panel.read_with(&cx, |panel, _| {
            assert!(panel.files.is_empty());
            assert!(panel.entries.is_empty());
        });
    }

    #[gpui::test]
    async fn test_confirming_a_match_previews_it_and_keeps_focus_in_the_results(
        cx: &mut TestAppContext,
    ) {
        let (_, workspace, panel, mut cx) = setup(cx).await;

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.search_options = SearchOptions::CASE_SENSITIVE;
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("TWO", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();

        let (file_index, match_index) = panel.read_with(&cx, |panel, _| {
            let file_index = panel
                .files
                .iter()
                .position(|file| file.file_name.as_ref() == "three.rs")
                .expect("three.rs should have a match");
            (file_index, 0)
        });
        workspace.update_in(&mut cx, |workspace, window, cx| {
            workspace.focus_panel::<SearchPanel>(window, cx);
        });
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.selected_entry = Some(Entry::Match {
                file: file_index,
                index: match_index,
            });
            window.focus(&panel.focus_handle, cx);
            panel.confirm(&Confirm, window, cx);
        });
        cx.run_until_parked();

        workspace.update_in(&mut cx, |workspace, _window, cx| {
            let editor = workspace
                .active_item(cx)
                .and_then(|item| item.act_as::<Editor>(cx))
                .expect("an editor should be open");
            editor.update(cx, |editor, cx| {
                let selection = editor
                    .selections
                    .newest::<Point>(&editor.display_snapshot(cx));
                assert_eq!(selection.range(), Point::new(0, 37)..Point::new(0, 40));
                assert!(editor.has_background_highlights(HighlightKey::SearchPanelFlash));
            });
            assert!(
                workspace.active_pane().read(cx).preview_item_id().is_some(),
                "↵ opens a preview tab"
            );
        });
        panel.update_in(&mut cx, |panel, window, _| {
            assert!(
                panel.focus_handle.is_focused(window),
                "focus stays in the results"
            );
        });

        cx.executor().advance_clock(ui::MoonDuration::SLOW);
        cx.run_until_parked();
        workspace.update_in(&mut cx, |workspace, _, cx| {
            let editor = workspace
                .active_item(cx)
                .and_then(|item| item.act_as::<Editor>(cx))
                .expect("an editor should be open");
            assert!(
                !editor
                    .read(cx)
                    .has_background_highlights(HighlightKey::SearchPanelFlash),
                "the match flashes once, for 400ms"
            );
        });
    }

    #[gpui::test]
    async fn test_opened_match_is_highlighted_like_a_buffer_search(cx: &mut TestAppContext) {
        let (_, workspace, panel, mut cx) = setup(cx).await;

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.search_options = SearchOptions::CASE_SENSITIVE;
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("ONE", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();

        panel.update_in(&mut cx, |panel, window, cx| {
            let file_index = panel
                .files
                .iter()
                .position(|file| file.file_name.as_ref() == "two.rs")
                .expect("two.rs should have matches");
            panel.open_match(file_index, 1, true, false, window, cx);
        });
        cx.run_until_parked();

        let editor = workspace.update_in(&mut cx, |workspace, window, cx| {
            let editor = workspace
                .active_item(cx)
                .and_then(|item| item.act_as::<Editor>(cx))
                .expect("an editor should be open");
            editor.update(cx, |editor, cx| {
                assert!(editor.has_background_highlights(HighlightKey::SearchPanelMatches));
                let search_match_background = cx.theme().colors().search_match_background;
                let highlighted_ranges = editor
                    .all_text_background_highlights(window, cx)
                    .into_iter()
                    .filter(|(_, color)| *color == search_match_background)
                    .map(|(range, _)| range.start.column()..range.end.column())
                    .collect::<Vec<_>>();
                assert_eq!(highlighted_ranges, vec![24..27, 35..38]);
            });
            editor
        });

        panel.update_in(&mut cx, |panel, window, cx| {
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("TWO", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();
        editor.read_with(&cx, |editor, _| {
            assert!(!editor.has_background_highlights(HighlightKey::SearchPanelMatches));
        });

        panel.update_in(&mut cx, |panel, window, cx| {
            let file_index = panel
                .files
                .iter()
                .position(|file| file.file_name.as_ref() == "two.rs")
                .expect("two.rs should have a match");
            panel.open_match(file_index, 0, true, false, window, cx);
        });
        cx.run_until_parked();
        editor.read_with(&cx, |editor, _| {
            assert!(editor.has_background_highlights(HighlightKey::SearchPanelMatches));
        });
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.set_active(false, window, cx);
        });
        editor.read_with(&cx, |editor, _| {
            assert!(
                !editor.has_background_highlights(HighlightKey::SearchPanelMatches),
                "hiding the panel clears the highlights"
            );
        });
    }

    #[gpui::test]
    async fn test_opened_match_behaves_like_a_buffer_search_match(cx: &mut TestAppContext) {
        use workspace::searchable::{SearchToken, SearchableItem as _};

        let (_, workspace, panel, mut cx) = setup(cx).await;
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.search_options = SearchOptions::CASE_SENSITIVE;
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("ONE", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();
        let file_index = panel.read_with(&cx, |panel, _| {
            panel
                .files
                .iter()
                .position(|file| file.file_name.as_ref() == "two.rs")
                .expect("two.rs should have matches")
        });
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.open_match(file_index, 0, true, false, window, cx);
        });
        cx.run_until_parked();
        let editor = workspace.update_in(&mut cx, |workspace, _, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.act_as::<Editor>(cx))
                .expect("an editor should be open")
        });

        cx.executor()
            .advance_clock(editor::SELECTION_HIGHLIGHT_DEBOUNCE_TIMEOUT);
        cx.run_until_parked();
        editor.read_with(&cx, |editor, _| {
            assert!(
                !editor.has_background_highlights(HighlightKey::SelectedTextHighlight),
                "a match opened from search should not highlight other occurrences of its text"
            );
        });

        editor.update_in(&mut cx, |editor, window, cx| {
            editor.fold_ranges(
                vec![Point::new(0, 35)..Point::new(0, 38)],
                false,
                window,
                cx,
            );
        });
        editor.update(&mut cx, |editor, cx| {
            assert!(!editor.display_text(cx).contains("one::ONE;"));
        });
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.open_match(file_index, 1, true, false, window, cx);
        });
        cx.run_until_parked();
        editor.update(&mut cx, |editor, cx| {
            assert!(
                editor.display_text(cx).contains("one::ONE;"),
                "opening a folded match unfolds it"
            );
        });

        editor.update_in(&mut cx, |editor, window, cx| {
            editor.update_matches(&[], None, SearchToken::default(), window, cx);
        });
        editor.read_with(&cx, |editor, _| {
            assert!(
                !editor.has_background_highlights(HighlightKey::SearchPanelMatches),
                "a find bar search replaces the panel highlights"
            );
        });

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.open_match(file_index, 0, true, false, window, cx);
            panel.set_active(false, window, cx);
        });
        cx.run_until_parked();
        editor.read_with(&cx, |editor, _| {
            assert!(
                !editor.has_background_highlights(HighlightKey::SearchPanelMatches),
                "highlights from an open that finished after the panel was hidden are skipped"
            );
        });
    }

    #[gpui::test]
    async fn test_deploy_search_opens_the_panel_with_the_query(cx: &mut TestAppContext) {
        let (_, workspace, panel, mut cx) = setup(cx).await;

        workspace.update_in(&mut cx, |workspace, window, cx| {
            ProjectSearchView::deploy_search(
                workspace,
                &DeploySearch {
                    query: Some("THREE".to_string()),
                    replace_enabled: true,
                    case_sensitive: Some(true),
                    ..DeploySearch::default()
                },
                window,
                cx,
            );
        });
        cx.run_until_parked();

        workspace.read_with(&cx, |workspace, cx| {
            assert!(workspace.left_dock().read(cx).is_open());
            assert!(
                workspace
                    .active_item(cx)
                    .and_then(|item| item.downcast::<ProjectSearchView>())
                    .is_none(),
                "the panel replaces the search tab"
            );
        });
        panel.update_in(&mut cx, |panel, window, cx| {
            assert!(panel.query_editor.focus_handle(cx).is_focused(window));
            assert_eq!(panel.query_text(cx), "THREE");
            assert!(panel.replace_enabled);
            assert!(panel.search_options.contains(SearchOptions::CASE_SENSITIVE));
            assert_eq!(file_names(panel), vec!["three.rs"]);
        });
    }

    #[gpui::test]
    async fn test_open_in_editor_keeps_the_results(cx: &mut TestAppContext) {
        let (_, workspace, panel, mut cx) = setup(cx).await;

        panel.update_in(&mut cx, |panel, window, cx| {
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("ONE", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.open_in_editor(&OpenInEditor, window, cx);
        });
        cx.run_until_parked();

        workspace.read_with(&cx, |workspace, cx| {
            let search_view = workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<ProjectSearchView>())
                .expect("a search tab should be open");
            let search_view = search_view.read(cx);
            assert_eq!(search_view.search_query_text(cx), "ONE");
            assert_eq!(search_view.get_matches(cx).len(), 7);
        });
    }

    #[gpui::test]
    async fn test_toolbar_buttons_work_while_an_editor_has_focus(cx: &mut TestAppContext) {
        let (_, workspace, panel, mut cx) = setup(cx).await;

        workspace.update_in(&mut cx, |workspace, window, cx| {
            workspace.open_panel::<SearchPanel>(window, cx);
        });
        panel.update_in(&mut cx, |panel, window, cx| {
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("ONE", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();

        let editor = workspace
            .update_in(&mut cx, |workspace, window, cx| {
                workspace.open_abs_path(
                    PathBuf::from(path!("/dir/one.rs")),
                    OpenOptions::default(),
                    window,
                    cx,
                )
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        cx.focus(&editor);
        cx.run_until_parked();

        let collapse_all = cx
            .debug_bounds("ICON-ChevronUpDown")
            .expect("the Collapse All button should be visible");
        cx.simulate_click(collapse_all.center(), gpui::Modifiers::none());
        cx.run_until_parked();

        panel.read_with(&cx, |panel, _| {
            assert_eq!(panel.entries.len(), panel.files.len());
        });
        editor.update_in(&mut cx, |editor, window, cx| {
            assert!(editor.focus_handle(cx).is_focused(window));
        });
    }

    #[gpui::test]
    async fn test_replace_all_saves_clean_buffers(cx: &mut TestAppContext) {
        let (fs, _, panel, mut cx) = setup(cx).await;

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.replace_enabled = true;
            panel.search_options = SearchOptions::CASE_SENSITIVE;
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("ONE", window, cx));
            panel
                .replacement_editor
                .update(cx, |editor, cx| editor.set_text("UNO", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.replace_all(&ReplaceAll, window, cx);
        });
        cx.run_until_parked();

        assert_eq!(
            fs.load(path!("/dir/one.rs").as_ref()).await.unwrap(),
            "const UNO: usize = 1;"
        );
        assert_eq!(
            fs.load(path!("/dir/two.rs").as_ref()).await.unwrap(),
            "const TWO: usize = one::UNO + one::UNO;"
        );
        panel.read_with(&cx, |panel, _| {
            assert_eq!(
                panel.match_count(),
                0,
                "replaced matches are gone after the refresh"
            );
        });
    }

    #[gpui::test]
    async fn test_replacing_one_match_or_file_does_not_search_again(cx: &mut TestAppContext) {
        let (fs, _, panel, mut cx) = setup(cx).await;

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.replace_enabled = true;
            panel.search_options = SearchOptions::CASE_SENSITIVE;
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text("ONE", window, cx));
            panel
                .replacement_editor
                .update(cx, |editor, cx| editor.set_text("UNO", window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();

        let search_id = panel.read_with(&cx, |panel, cx| {
            assert_eq!(panel.match_count(), 4);
            panel.search.read(cx).search_id
        });
        let file_index = |panel: &SearchPanel, name: &str| {
            panel
                .files
                .iter()
                .position(|file| file.file_name.as_ref() == name)
                .unwrap()
        };

        panel.update_in(&mut cx, |panel, window, cx| {
            let two = file_index(panel, "two.rs");
            panel.replace_match(two, 1, window, cx);
        });
        cx.run_until_parked();

        assert_eq!(
            fs.load(path!("/dir/two.rs").as_ref()).await.unwrap(),
            "const TWO: usize = one::ONE + one::UNO;"
        );
        panel.read_with(&cx, |panel, cx| {
            assert_eq!(panel.search.read(cx).search_id, search_id);
            assert_eq!(panel.match_count(), 3);
            assert_eq!(panel.files[file_index(panel, "two.rs")].matches.len(), 1);
            assert_eq!(panel.entries.len(), 6);
        });

        panel.update_in(&mut cx, |panel, window, cx| {
            let three = file_index(panel, "three.rs");
            panel.replace_file(three, window, cx);
        });
        cx.run_until_parked();

        assert_eq!(
            fs.load(path!("/dir/three.rs").as_ref()).await.unwrap(),
            "const THREE: usize = one::UNO + two::TWO;"
        );
        assert_eq!(
            fs.load(path!("/dir/one.rs").as_ref()).await.unwrap(),
            "const ONE: usize = 1;"
        );
        panel.read_with(&cx, |panel, cx| {
            assert_eq!(panel.search.read(cx).search_id, search_id);
            assert_eq!(panel.match_count(), 2);
            let mut names = file_names(panel);
            names.sort();
            assert_eq!(names, vec!["one.rs", "two.rs"]);
        });
    }

    fn match_line_in(text: &str, start: (u32, usize), end: (u32, usize)) -> MatchLine {
        let buffer = text::Buffer::new(
            text::ReplicaId::LOCAL,
            BufferId::new(1).unwrap(),
            text.to_string(),
        );
        match_line_between(
            buffer.snapshot(),
            Point::new(start.0, start.1 as u32),
            Point::new(end.0, end.1 as u32),
        )
    }

    #[test]
    fn test_match_line_keeps_short_lines_whole() {
        let line = match_line_in("    let value = compute(input);", (0, 16), (0, 23));
        assert_eq!(line.text, "let value = compute(input);");
        assert_eq!(&line.text[line.match_range], "compute");

        let line = match_line_in("first\n\t\tNEEDLE\nlast", (1, 2), (1, 8));
        assert_eq!(line.text, "NEEDLE");
        assert_eq!(line.match_range, 0..6);

        let line = match_line_in("  start NEEDLE\nrest", (0, 8), (1, 2));
        assert_eq!(line.text, "start NEEDLE");
        assert_eq!(&line.text[line.match_range], "NEEDLE");
    }

    #[test]
    fn test_match_line_trims_context_around_the_match() {
        let text = format!("{}NEEDLE{}", "a".repeat(40), "b".repeat(200));
        let line = match_line_in(&text, (0, 40), (0, 46));
        assert_eq!(
            line.text,
            format!(
                "…{}NEEDLE{}…",
                "a".repeat(LEFT_CONTEXT_CHARS),
                "b".repeat(RIGHT_CONTEXT_CHARS)
            )
        );
        assert_eq!(&line.text[line.match_range], "NEEDLE");

        let text = format!("{}  NEEDLE", " ".repeat(2000));
        let line = match_line_in(&text, (0, 2002), (0, 2008));
        assert_eq!(line.text, "NEEDLE");
    }

    #[test]
    fn test_match_line_reads_a_bounded_part_of_huge_lines() {
        let text = format!("{}NEEDLE{}", "€".repeat(300_000), "€".repeat(300_000));
        let line = match_line_in(&text, (0, 900_000), (0, 900_006));
        assert_eq!(
            line.text,
            format!(
                "…{}NEEDLE{}…",
                "€".repeat(LEFT_CONTEXT_CHARS),
                "€".repeat(RIGHT_CONTEXT_CHARS)
            )
        );
        assert_eq!(&line.text[line.match_range], "NEEDLE");

        let line = match_line_in(&text, (0, 300), (0, 1_500_000));
        assert_eq!(
            line.text,
            format!(
                "…{}{}…",
                "€".repeat(LEFT_CONTEXT_CHARS),
                "€".repeat(MAX_MATCH_CHARS)
            )
        );
        assert_eq!(
            line.match_range,
            "…".len() + LEFT_CONTEXT_CHARS * 3
                ..("…".len() + (LEFT_CONTEXT_CHARS + MAX_MATCH_CHARS) * 3)
        );
    }

    fn set_query(panel: &Entity<SearchPanel>, query: &str, cx: &mut VisualTestContext) {
        panel.update_in(cx, |panel, window, cx| {
            panel
                .query_editor
                .update(cx, |editor, cx| editor.set_text(query, window, cx));
            panel.search(SearchMode::Manual, cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_replace_all_then_undo(cx: &mut TestAppContext) {
        let (fs, _, panel, mut cx) = setup(cx).await;
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.replace_enabled = true;
            panel.search_options = SearchOptions::CASE_SENSITIVE;
            panel
                .replacement_editor
                .update(cx, |editor, cx| editor.set_text("UNO", window, cx));
        });
        set_query(&panel, "ONE", &mut cx);

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.replace_all(&ReplaceAll, window, cx);
            assert!(
                panel.confirm_replace.is_none(),
                "three files replace without asking"
            );
        });
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/dir/one.rs").as_ref()).await.unwrap(),
            "const UNO: usize = 1;"
        );

        let toast = cx.update(|_, cx| {
            workspace_spi::with_notices(cx, |notices| {
                notices
                    .values()
                    .map(|notice| {
                        (
                            notice.title.to_string(),
                            notice
                                .actions
                                .iter()
                                .map(|action| action.action.name())
                                .collect::<Vec<_>>(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        });
        assert_eq!(
            toast,
            Some(vec![(
                search_panel_scene::replaced_toast_text(4, 3),
                vec!["search_panel::UndoReplace"]
            )]),
            "the toast offers Undo"
        );

        // The toast's Undo is dispatched from wherever focus is, here the workspace.
        cx.dispatch_action(UndoReplace);
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/dir/one.rs").as_ref()).await.unwrap(),
            "const ONE: usize = 1;"
        );
        assert_eq!(
            fs.load(path!("/dir/two.rs").as_ref()).await.unwrap(),
            "const TWO: usize = one::ONE + one::ONE;"
        );
        panel.read_with(&cx, |panel, _| {
            assert_eq!(panel.match_count(), 4, "the search runs again after undo");
            assert!(panel.replace_undo_stack.is_empty());
        });
    }

    #[gpui::test]
    async fn test_replace_all_over_fifty_files_asks_first(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        let files: serde_json::Map<String, serde_json::Value> = (0..51)
            .map(|index| (format!("file_{index}.rs"), json!("let backoff = 1;")))
            .collect();
        fs.insert_tree(path!("/many"), serde_json::Value::Object(files))
            .await;
        let project = Project::test(fs.clone(), [path!("/many").as_ref()], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let panel = workspace.update_in(&mut cx, |workspace, window, cx| {
            let panel = SearchPanel::new(workspace, window, cx);
            workspace.add_panel(panel.clone(), window, cx);
            panel
        });
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.replace_enabled = true;
            panel
                .replacement_editor
                .update(cx, |editor, cx| editor.set_text("retry_delay", window, cx));
        });
        set_query(&panel, "backoff", &mut cx);

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.replace_all(&ReplaceAll, window, cx);
            assert_eq!(
                panel.confirm_replace,
                Some(ReplaceSize {
                    matches: 51,
                    files: 51
                })
            );
            panel.cancel(&Cancel, window, cx);
            assert!(panel.confirm_replace.is_none());
        });
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/many/file_0.rs").as_ref()).await.unwrap(),
            "let backoff = 1;",
            "Cancel replaces nothing"
        );

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.replace_all(&ReplaceAll, window, cx);
            panel.confirm(&Confirm, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            fs.load(path!("/many/file_50.rs").as_ref()).await.unwrap(),
            "let retry_delay = 1;"
        );
    }

    #[gpui::test]
    async fn test_scope_limits_the_search_to_a_folder(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/scoped"),
            json!({
                "src": {
                    "http": { "client.rs": "const TIMEOUT: u64 = 30;" },
                    "agent": { "retry.rs": "const TIMEOUT: u64 = 5;" },
                },
            }),
        )
        .await;
        let project = Project::test(fs.clone(), [path!("/scoped").as_ref()], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let panel = workspace.update_in(&mut cx, |workspace, window, cx| {
            let panel = SearchPanel::new(workspace, window, cx);
            workspace.add_panel(panel.clone(), window, cx);
            panel
        });
        workspace.update_in(&mut cx, |workspace, window, cx| {
            SearchPanel::deploy_in_directory(workspace, "src/http".to_string(), window, cx);
        });
        set_query(&panel, "TIMEOUT", &mut cx);
        panel.read_with(&cx, |panel, _| {
            assert_eq!(panel.scope.as_deref(), Some("src/http"));
            assert_eq!(file_names(panel), vec!["client.rs"]);
        });

        panel.update_in(&mut cx, |panel, window, cx| {
            panel.clear_scope(&ClearScope, window, cx);
        });
        cx.run_until_parked();
        panel.read_with(&cx, |panel, _| {
            assert!(panel.scope.is_none());
            assert_eq!(panel.files.len(), 2);
        });
    }

    #[gpui::test]
    async fn test_invalid_regex_keeps_results_and_names_the_position(cx: &mut TestAppContext) {
        let (_, _, panel, mut cx) = setup(cx).await;
        set_query(&panel, "ONE", &mut cx);
        panel.update_in(&mut cx, |panel, _, cx| {
            panel.toggle_search_option(SearchOptions::REGEX, cx);
        });
        set_query(&panel, "O(NE", &mut cx);
        panel.read_with(&cx, |panel, _| {
            assert_eq!(
                panel.error.as_deref(),
                Some("Unclosed group at position 1: O(NE")
            );
            assert!(!panel.files.is_empty(), "the previous results stay, dimmed");
        });
    }

    #[gpui::test]
    async fn test_dismiss_and_step_through_matches(cx: &mut TestAppContext) {
        let (_, workspace, panel, mut cx) = setup(cx).await;
        panel.update_in(&mut cx, |panel, _, _| {
            panel.search_options = SearchOptions::CASE_SENSITIVE;
        });
        set_query(&panel, "TWO", &mut cx);
        panel.read_with(&cx, |panel, _| assert_eq!(panel.match_count(), 2));

        panel.update_in(&mut cx, |panel, _, cx| panel.dismiss_match(0, 0, cx));
        cx.run_until_parked();
        panel.read_with(&cx, |panel, _| assert_eq!(panel.match_count(), 1));

        workspace.update_in(&mut cx, |workspace, window, cx| {
            step_through_matches(workspace, Direction::Next, window, cx);
        });
        cx.run_until_parked();
        panel.read_with(&cx, |panel, _| {
            assert!(matches!(panel.selected_entry, Some(Entry::Match { .. })));
        });
        workspace.read_with(&cx, |workspace, cx| {
            assert!(workspace.active_item(cx).is_some(), "the match opened");
        });
    }

    #[gpui::test]
    async fn test_every_card_cell_renders(cx: &mut TestAppContext) {
        struct CellHost(&'static str);
        impl Render for CellHost {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                crate::search_panel_scene::search_panel_cell(self.0, window, cx)
                    .unwrap_or_else(|| div().child("missing cell").into_any_element())
            }
        }
        let (_, _, _, mut cx) = setup(cx).await;
        for (id, width, height) in crate::search_panel_scene::SEARCH_PANEL_CELLS {
            let host = cx.update(|_, cx| cx.new(|_| CellHost(id)));
            cx.draw(
                gpui::point(px(0.), px(0.)),
                gpui::size(px(*width), px(*height)),
                |_, _| div().size_full().child(host.clone()),
            );
        }
        cx.update(|window, cx| {
            assert!(crate::search_panel_scene::search_panel_cell("missing", window, cx).is_none());
        });
    }
}
