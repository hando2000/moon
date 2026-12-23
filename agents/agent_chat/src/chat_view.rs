mod approval;
mod attachments;
mod background_tasks;
mod completion;
mod composer;
mod dictation;
mod diff_view;
mod image_viewer;
mod links;
mod markdown_styles;
mod mermaid;
mod outline;
mod persistence;
mod queue_panel;
mod reading;
mod render_helpers;
pub mod scene;
mod search;
mod side_pane;
mod todo_panel;
mod tool_rows;
mod transcript;
mod transcript_rows;

pub(crate) use render_helpers::code_font;
use render_helpers::*;
pub(crate) use search::ChatMatch;
use transcript::*;

use crate::agent_chat_settings::AgentChatSendKey;
use crate::{
    AgentChatSettings, MoveChatToPanel, MoveChatToTab, RenameChat, Send, Stop, SubmitAnswer,
    chat_style::{
        Chip, accent, agent_loader, flavour_seed, flavour_word, format_elapsed, hairline, ink,
        page, text_faint, ui,
    },
    model_picker::{ModelPicker, Selection, agent_icon},
    session::{AgentSession, AgentStore, Entry, PendingQuestion, Prompt, ToolEntry, ToolStatus},
    slash_commands::{CommandToken, app_command_for_text, contributed_command_for_text},
    usage_rings::{UsageCard, limit_notice},
};
use agent_harness::{ToolCall, UserInputAnswer, UserInputQuestion, view};
use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent, display_map::HighlightKey};
use gpui::ExternalPaths;
use gpui::Font;
#[cfg(test)]
use gpui::ListOffset;
use gpui::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, Bounds, ClipboardItem, Context, Entity,
    EventEmitter, FocusHandle, Focusable, FontWeight, Hsla, IntoElement, KeyContext, ObjectFit,
    ParentElement, Pixels, Render, ScrollHandle, SharedString, StyleRefinement, Styled,
    Subscription, Svg, Task, TextStyleRefinement, Transformation, UnderlineStyle, WeakEntity,
    Window, canvas, div, ease_out_quint, img, point, px, radians, svg,
};
use gpui::{FollowMode, ListAlignment, ListState, list};
use markdown::{
    CodeBlockRenderer, HeadingLevelStyles, Markdown, MarkdownElement, MarkdownFont,
    MarkdownOptions, MarkdownStyle, TABLE_GROUP, TableActionsFn, parser::CodeBlockKind,
};
use mermaid_render::{Diagram, DiagramTheme, MermaidDiagrams};
use project::Project;
use settings::Settings as _;
use std::time::Instant;
use std::{
    cell::Cell,
    ops::Range,
    rc::Rc,
    {sync::Arc, time::Duration},
};
use theme::ActiveTheme as _;
use theme_settings::ThemeSettings;
use ui::{Icon, IconName, IconSize, Label, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    DraggedSelection, Workspace,
    item::{Item, ItemEvent, TabContentParams},
};

const CONTENT_WIDTH: f32 = 736.;
const COMPOSER_WIDTH: f32 = CONTENT_WIDTH + 32.;
const SIDE_GUTTER: f32 = 48.;
const LIST_OVERDRAW: f32 = 1200.;
const SCROLL_BUTTON_THRESHOLD: f32 = 320.;
const AT_BOTTOM: f32 = 2.;
const COMPOSER_RADIUS: f32 = 26.;
const USER_COLLAPSED_LINES: usize = 5;
const USER_COLLAPSE_CHARS: usize = 400;
const USER_LINE_HEIGHT: f32 = 22.;
const USER_TOGGLE_GAP: f32 = 8.;
const ATTACHMENT_THUMB_WIDTH: f32 = 112.;
const ATTACHMENT_THUMB_HEIGHT: f32 = 80.;
const GENERATED_IMAGE_MAX_WIDTH: f32 = 512.;
const GENERATED_IMAGE_MAX_HEIGHT: f32 = 420.;
const SPACE_SM: f32 = 8.;
const SPACE_MD: f32 = 12.;
const SPACE_LG: f32 = 16.;
const FIRST_ROW_BREATHING_ROOM: f32 = 10.;
const TRANSCRIPT_BOTTOM_PAD: f32 = 32.;
const REVEALED_HIGHLIGHT_PAD: f32 = 10.;
const MD_BLOCK_GAP: f32 = 12.;
const TREE_TRUNK_X: f32 = 12.5;
const CHIP_HEIGHT: f32 = 38.;
const CHIP_CARD_HEIGHT: f32 = 30.;
const CHIP_HEADER_HEIGHT: f32 = CHIP_CARD_HEIGHT - 2.;
const CHIPS_TOP_PAD: f32 = 2.;
const TOOL_GROUP_HEADER_HEIGHT: f32 = 26.;
const TOOL_LINE_GAP: f32 = 4.;
const GROUP_CHEVRON_WIDTH: f32 = 22.;
const GROUP_HEADER_GAP: f32 = 6.;
const TOOL_TEXT_SIZE: f32 = 12.;
const THOUGHT_BODY_SIZE: f32 = 15.;
const THOUGHT_CODE_SIZE: f32 = 14.;
const TOOL_LINE_HEIGHT: f32 = 18.;
const DETAIL_SEPARATOR: f32 = 1.;
const BLOB_AFFORDANCE_HEIGHT: f32 = 24.;
const CALL_WRAP_COLUMNS: usize = 80;
const OUTPUT_MAX_LINES: usize = 24;
const OUTPUT_LINE_HEIGHT: f32 = 18.;
const CODE_HEADER_HEIGHT: f32 = 28.;
const CODE_ACTION_SIZE: f32 = 22.;
const DIAGRAM_MAX_HEIGHT: f32 = 480.;
const COPIED_FEEDBACK: Duration = Duration::from_millis(1200);
const DOWNLOADED_FEEDBACK: Duration = Duration::from_secs(3);
const REVEALED_HIGHLIGHT: Duration = Duration::from_secs(2);
const AUTO_ADVANCE: Duration = Duration::from_millis(220);
const USAGE_POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);
const SEARCH_REFRESH_DELAY: Duration = Duration::from_millis(250);
const GLIDE: Duration = Duration::from_millis(280);
const GLIDE_FRAME: Duration = Duration::from_millis(16);
const MAX_CONTEXT_SNIPPET_CHARS: usize = 4_000;
const MAX_CONTEXT_SNIPPET_LINES: usize = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorContextSnippet {
    pub display_path: SharedString,
    pub full_path: Option<std::path::PathBuf>,
    pub start_line: u32,
    pub end_line: u32,
    pub selected_text: Option<String>,
}

impl EditorContextSnippet {
    pub fn chip_label(&self) -> SharedString {
        let name = self
            .full_path
            .as_deref()
            .and_then(|path| path.file_name())
            .or_else(|| std::path::Path::new(self.display_path.as_ref()).file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.display_path.to_string());
        Self::format_location(&name, self.start_line, self.end_line).into()
    }

    pub fn full_display_label(&self) -> SharedString {
        Self::format_location(self.display_path.as_ref(), self.start_line, self.end_line).into()
    }

    pub fn format_for_prompt(&self) -> String {
        let header = format!("Context: `{}`", self.full_display_label());
        match self
            .selected_text
            .as_deref()
            .filter(|text| !text.trim().is_empty())
        {
            Some(text) => {
                let fence = fence_for(text);
                let language = self.language_tag();
                format!("{header}\n{fence}{language}\n{text}\n{fence}")
            }
            None => header,
        }
    }

    fn format_location(path: &str, start_line: u32, end_line: u32) -> String {
        if start_line == 0 || end_line == 0 {
            path.to_string()
        } else if start_line >= end_line {
            format!("{path}:{start_line}")
        } else {
            format!("{path}:{start_line}-{end_line}")
        }
    }

    fn language_tag(&self) -> &str {
        let extension = self
            .full_path
            .as_deref()
            .and_then(|path| path.extension())
            .or_else(|| std::path::Path::new(self.display_path.as_ref()).extension())
            .and_then(|extension| extension.to_str())
            .unwrap_or_default();
        match extension.to_ascii_lowercase().as_str() {
            "rs" => "rust",
            "ts" | "mts" | "cts" => "ts",
            "tsx" => "tsx",
            "js" | "mjs" | "cjs" => "js",
            "jsx" => "jsx",
            "py" => "python",
            "json" | "jsonc" => "json",
            "toml" => "toml",
            "yaml" | "yml" => "yaml",
            "md" | "markdown" => "markdown",
            "sh" | "zsh" | "bash" => "sh",
            "css" => "css",
            "html" => "html",
            "go" => "go",
            "java" => "java",
            "c" => "c",
            "cc" | "cpp" | "cxx" | "hpp" | "h" => "cpp",
            "sql" => "sql",
            _ => "",
        }
    }
}

/// The branch the project is on, which a chat remembers with each message sent.
pub(crate) fn current_branch(project: &Entity<Project>, cx: &App) -> Option<String> {
    let repository = project.read(cx).active_repository(cx)?;
    Some(repository.read(cx).branch.as_ref()?.name().to_owned())
}

fn fence_for(text: &str) -> String {
    let mut max_run = 0usize;
    let mut current_run = 0usize;
    for character in text.chars() {
        if character == '`' {
            current_run += 1;
            max_run = max_run.max(current_run);
        } else {
            current_run = 0;
        }
    }
    "`".repeat((max_run + 1).max(3))
}

pub(crate) fn cap_snippet_text(raw: &str, max_chars: usize, max_lines: usize) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    let mut output = String::new();
    let mut char_count = 0usize;
    let mut truncated = false;
    for (line_count, segment) in trimmed.split_inclusive('\n').enumerate() {
        if line_count >= max_lines {
            truncated = true;
            break;
        }
        let segment_chars = segment.chars().count();
        if char_count + segment_chars > max_chars {
            let remaining = max_chars.saturating_sub(char_count);
            for character in segment.chars().take(remaining) {
                output.push(character);
            }
            truncated = true;
            break;
        }
        output.push_str(segment);
        char_count += segment_chars;
    }
    let result = output.trim_end_matches(['\r', '\n']).to_string();
    if result.is_empty() {
        return None;
    }
    if truncated {
        Some(format!("{result}\n… (truncated)"))
    } else {
        Some(result)
    }
}

pub(crate) fn extract_editor_context(
    editor: &Entity<Editor>,
    cx: &mut App,
) -> Option<EditorContextSnippet> {
    editor.update(cx, |editor, cx| {
        let buffer = editor.buffer().read(cx);
        let (display_path, full_path) = if let Some(singleton) = buffer.as_singleton() {
            let buffer_ref = singleton.read(cx);
            if buffer_ref.file().is_none() && buffer_ref.is_empty() {
                return None;
            }
            if let Some(file) = buffer_ref.file() {
                let full = file.full_path(cx);
                let display = project::File::from_dyn(Some(file))
                    .map(|project_file| project_file.path.as_unix_str().to_string())
                    .unwrap_or_else(|| full.to_string_lossy().into_owned());
                (SharedString::from(display), Some(full))
            } else {
                let title = editor.title(cx);
                let display = if title.trim().is_empty() {
                    ui_text::text!("untitled")
                } else {
                    SharedString::from(title.into_owned())
                };
                (display, None)
            }
        } else {
            let title = editor.title(cx);
            if title.trim().is_empty() {
                return None;
            }
            (SharedString::from(title.into_owned()), None)
        };
        let snapshot = editor.display_snapshot(cx);
        let selection = editor.selections.newest_adjusted(&snapshot);
        let range = selection.range();
        let start_line = range.start.row + 1;
        let end_line = if range.end.column == 0 && range.end.row > range.start.row {
            range.end.row
        } else {
            range.end.row + 1
        };
        let selected_text = if selection.is_empty() {
            None
        } else {
            let buffer_snapshot = snapshot.buffer_snapshot();
            let mut collected = String::new();
            for chunk in buffer_snapshot.text_for_range(range) {
                collected.push_str(chunk);
                if collected.len() > MAX_CONTEXT_SNIPPET_CHARS * 4 + 64 {
                    break;
                }
            }
            cap_snippet_text(
                &collected,
                MAX_CONTEXT_SNIPPET_CHARS,
                MAX_CONTEXT_SNIPPET_LINES,
            )
        };
        Some(EditorContextSnippet {
            display_path,
            full_path,
            start_line,
            end_line,
            selected_text,
        })
    })
}

#[derive(Clone)]
struct SubagentRef {
    id: String,
    title: SharedString,
}

pub struct ChatView {
    session: Entity<AgentSession>,
    subagent: Option<SubagentRef>,
    host: Option<WeakEntity<ChatView>>,
    docked: bool,
    side_pane: Option<side_pane::SidePane>,
    side_pane_openings: usize,
    _side_pane_load: Task<()>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    store: Entity<AgentStore>,
    project: Entity<Project>,
    composer: Entity<Editor>,
    composer_placeholder: SharedString,
    list: ListState,
    transcript: Transcript,
    hovered_row: Option<Row>,
    frame_message_style: Option<MarkdownStyle>,
    scanned_entries: usize,
    scanned_regroups: usize,
    scanned_tail: Option<(gpui::EntityId, usize)>,
    latest_todo: Option<usize>,
    tab_state: Option<TabState>,
    search_refresh_pending: bool,
    _search_refresh: Task<()>,
    has_rendered: bool,
    update_check_due: bool,
    window_active: bool,
    images: Entity<image_viewer::ChatImageCache>,
    show_scroll_button: bool,
    expanded_rows: HashSet<String>,
    group_overrides: HashMap<String, bool>,
    expanded_users: HashSet<usize>,
    expanded_questions: HashSet<String>,
    user_markdown: HashMap<usize, Entity<Markdown>>,
    parse_watchers: HashMap<gpui::EntityId, Subscription>,
    selected_options: HashMap<String, Vec<String>>,
    question_pages: HashMap<String, usize>,
    answer_editors: HashMap<String, (Entity<Editor>, Subscription)>,
    question_focus: FocusHandle,
    command_menu: Option<completion::CompletionMenu>,
    mention_results: Vec<completion::MentionItem>,
    _mention_search: Task<()>,
    context_results: Vec<completion::ContextRow>,
    _context_search: Task<()>,
    _context_fetch: Task<()>,
    composer_skills: Vec<agent_harness::SkillRef>,
    attachments: Vec<std::path::PathBuf>,
    attached_contexts: Vec<EditorContextSnippet>,
    was_working: bool,
    last_turn_stopped: bool,
    lightbox: Option<image_viewer::Lightbox>,
    generated_image_layouts: std::cell::RefCell<HashMap<std::path::PathBuf, Option<(Pixels, f32)>>>,
    diff_cache: std::cell::RefCell<HashMap<String, Arc<diff_view::FileDiffView>>>,
    diff_tasks: std::cell::RefCell<Vec<Task<()>>>,
    full_output: HashSet<String>,
    dictation: dictation::DictationState,
    dictation_model_ready: std::cell::Cell<Option<bool>>,
    _dictation_levels: Task<()>,
    _dictation_events: Task<()>,
    _dictation_download: Task<()>,
    _glide: Task<()>,
    contributed_command: Task<()>,
    container_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    root_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    painted_rows: Rc<std::cell::RefCell<HashMap<Row, Bounds<Pixels>>>>,
    this: WeakEntity<ChatView>,
    rename_editor: Option<Entity<Editor>>,
    _rename_subscription: Option<Subscription>,
    background_ticking: bool,
    _background_tick: Task<()>,
    search: search::SearchState,
    outline_hover: Option<usize>,
    expanded_work: HashSet<usize>,
    todo_panel: todo_panel::TodoPanelState,
    known_paths: HashMap<std::path::PathBuf, links::PathState>,
    next_path_recheck: Option<Instant>,
    link_menu: Option<links::LinkMenu>,
    diagrams: Entity<MermaidDiagrams>,
    diagram_theme: Option<(Arc<theme::Theme>, DiagramTheme)>,
    diagram_images: HashMap<u64, Arc<gpui::Image>>,
    diagram_sources: HashSet<String>,
    diagram_generation: usize,
    diagram_sources_shown: HashSet<String>,
    editing_queued: Option<queue_panel::QueuedEdit>,
    lightbox_focus: FocusHandle,
    attachment_error: Option<SharedString>,
    staging_count: usize,
    dismissed_command: Option<CommandToken>,
    command_scroll: ScrollHandle,
    model_picker: PopoverMenuHandle<ModelPicker>,
    usage_card: PopoverMenuHandle<UsageCard>,
    usage_opens_on_accounts: Rc<Cell<bool>>,
    /// An old chat opened from the history. It starts no agent and has no tab until a message
    /// is sent.
    reading: bool,
    copied: Option<SharedString>,
    install_help: Option<usize>,
    revealed_turn: Option<usize>,
    flavour_seed: u64,
    _copied_reset: Task<()>,
    _revealed_reset: Task<()>,
    _auto_advance: Task<()>,
    _poll_usage: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl ChatView {
    pub fn new(
        session: Entity<AgentSession>,
        store: Entity<AgentStore>,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(session, None, store, project, workspace, window, cx)
    }

    fn build(
        session: Entity<AgentSession>,
        subagent: Option<SubagentRef>,
        store: Entity<AgentStore>,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let flavour = flavour_seed(&session.read(cx).metadata().id);
        let placeholder = scene::composer_placeholder(
            scene::ComposerState::Ready,
            &agent_spi::agent_registry(cx).display_name(session.read(cx).kind()),
        );
        let composer = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 10, window, cx);
            editor.set_placeholder_text(&placeholder, window, cx);
            editor.set_bar_cursor_width(px(1.), cx);
            editor.set_text_style_refinement(TextStyleRefinement {
                font_size: Some(ui(13.).into()),
                line_height: Some(ui(20.).into()),
                ..Default::default()
            });
            editor
        });
        let markdown = store.read(cx).languages().language_for_name("Markdown");
        cx.spawn({
            let composer = composer.clone();
            async move |_, cx| {
                let Some(markdown) = markdown.await.log_err() else {
                    return;
                };
                composer.update(cx, |editor, cx| {
                    if let Some(buffer) = editor.buffer().read(cx).as_singleton() {
                        buffer.update(cx, |buffer, cx| buffer.set_language(Some(markdown), cx));
                    }
                });
            }
        })
        .detach();
        let list = ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW));
        list.set_follow_mode(FollowMode::Tail);
        let diagrams = cx.new(|_| MermaidDiagrams::default());
        let images = image_viewer::ChatImageCache::new(cx);
        let initial_working = session.read(cx).is_working();
        let mut subscriptions = vec![
            cx.observe_in(&session, window, |this, session, window, cx| {
                if session.read(cx).is_deleted() {
                    cx.emit(ItemEvent::CloseItem);
                    return;
                }
                let was_working = this.was_working;
                let is_working = session.read(cx).is_working();
                this.was_working = is_working;
                if is_working {
                    this.last_turn_stopped = false;
                } else if was_working {
                    let session_ref = session.read(cx);
                    this.last_turn_stopped =
                        !session_ref.run_failed() && session_ref.metadata().outcome.is_none();
                } else if session.read(cx).run_failed() {
                    this.last_turn_stopped = false;
                }
                this.sync_transcript(cx);
                this.schedule_search_refresh(cx);
                if this.subagent.is_none() {
                    this.sync_answer_editors(window, cx);
                }
                this.sync_tab(cx);
                cx.notify();
            }),
            cx.subscribe(&composer, |this, _, event: &EditorEvent, cx| match event {
                EditorEvent::BufferEdited => {
                    this.update_command_menu(cx);
                    cx.notify();
                }
                EditorEvent::SelectionsChanged { .. } => this.update_command_menu(cx),
                _ => {}
            }),
            cx.on_release(|this, cx| {
                this.clear_search_highlights(cx);
                this.release_diagram_images(cx);
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                this.window_active = window.is_window_active();
                if this.window_active && this.has_rendered && this.subagent.is_none() {
                    let kind = this.session.read(cx).kind().clone();
                    this.store.update(cx, |store, cx| {
                        if store.model_discovery_failure(&kind).is_some() {
                            store.ensure_models(kind.clone(), cx);
                        }
                        store.refresh_plan_usage(&kind, false, cx);
                    });
                }
                cx.notify();
            }),
            cx.observe(&store, |this, _, cx| {
                if this.subagent.is_none() {
                    this.pin_default_settings(cx);
                }
                cx.notify();
            }),
            cx.observe(&diagrams, |this, _, cx| {
                this.track_diagram_images(cx);
                cx.notify();
            }),
        ];
        if subagent.is_none()
            && let Some(tracker) = agent_changes::agent_changes(cx)
        {
            subscriptions.push(cx.observe(&tracker, |_, _, cx| cx.notify()));
        }
        let mut view = Self {
            session,
            subagent,
            host: None,
            docked: false,
            side_pane: None,
            side_pane_openings: 0,
            _side_pane_load: Task::ready(()),
            workspace,
            focus_handle: cx.focus_handle(),
            store,
            project,
            composer,
            composer_placeholder: placeholder,
            list,
            transcript: Transcript::default(),
            hovered_row: None,
            frame_message_style: None,
            scanned_entries: 0,
            scanned_regroups: 0,
            scanned_tail: None,
            latest_todo: None,
            tab_state: None,
            search_refresh_pending: false,
            _search_refresh: Task::ready(()),
            has_rendered: false,
            update_check_due: false,
            window_active: window.is_window_active(),
            images,
            show_scroll_button: false,
            expanded_rows: HashSet::default(),
            group_overrides: HashMap::default(),
            expanded_users: HashSet::default(),
            expanded_questions: HashSet::default(),
            user_markdown: HashMap::default(),
            parse_watchers: HashMap::default(),
            selected_options: HashMap::default(),
            question_pages: HashMap::default(),
            answer_editors: HashMap::default(),
            question_focus: cx.focus_handle(),
            command_menu: None,
            mention_results: Vec::new(),
            _mention_search: Task::ready(()),
            context_results: Vec::new(),
            _context_search: Task::ready(()),
            _context_fetch: Task::ready(()),
            composer_skills: Vec::new(),
            attachments: Vec::new(),
            attached_contexts: Vec::new(),
            was_working: initial_working,
            last_turn_stopped: false,
            lightbox: None,
            generated_image_layouts: Default::default(),
            diff_cache: Default::default(),
            diff_tasks: Default::default(),
            full_output: HashSet::default(),
            dictation: dictation::DictationState::Idle,
            dictation_model_ready: Default::default(),
            _dictation_levels: Task::ready(()),
            _dictation_events: Task::ready(()),
            _dictation_download: Task::ready(()),
            _glide: Task::ready(()),
            contributed_command: Task::ready(()),
            container_bounds: Default::default(),
            root_bounds: Default::default(),
            painted_rows: Default::default(),
            this: cx.entity().downgrade(),
            rename_editor: None,
            _rename_subscription: None,
            background_ticking: false,
            _background_tick: Task::ready(()),
            search: Default::default(),
            outline_hover: None,
            expanded_work: HashSet::default(),
            todo_panel: Default::default(),
            known_paths: HashMap::default(),
            next_path_recheck: None,
            link_menu: None,
            diagrams,
            diagram_theme: None,
            diagram_images: HashMap::default(),
            diagram_sources: HashSet::default(),
            diagram_generation: 0,
            diagram_sources_shown: HashSet::default(),
            editing_queued: None,
            lightbox_focus: cx.focus_handle(),
            attachment_error: None,
            staging_count: 0,
            dismissed_command: None,
            command_scroll: ScrollHandle::new(),
            model_picker: PopoverMenuHandle::default(),
            usage_card: PopoverMenuHandle::default(),
            usage_opens_on_accounts: Rc::default(),
            reading: false,
            copied: None,
            install_help: None,
            revealed_turn: None,
            flavour_seed: flavour,
            _copied_reset: Task::ready(()),
            _revealed_reset: Task::ready(()),
            _auto_advance: Task::ready(()),
            _poll_usage: Task::ready(()),
            _subscriptions: subscriptions,
        };
        view.pin_default_settings(cx);
        view.sync_answer_editors(window, cx);
        view.sync_transcript(cx);
        view.tab_state = Some(view.current_tab_state(cx));
        view
    }

    fn start_lookups(&mut self, cx: &mut Context<Self>) {
        let kind = self.session.read(cx).kind().clone();
        let check_update = std::mem::take(&mut self.update_check_due);
        let store = self.store.clone();
        cx.defer(move |cx| {
            store.update(cx, |store, cx| {
                store.ensure_models(kind.clone(), cx);
                store.refresh_plan_usage(&kind, false, cx);
                if check_update {
                    store.update_agent_if_due(&kind, cx);
                }
            })
        });
        self._poll_usage = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(USAGE_POLL_INTERVAL).await;
                let polled = this.update(cx, |this, cx| {
                    if this.window_active {
                        let kind = this.session.read(cx).kind().clone();
                        this.store
                            .update(cx, |store, cx| store.refresh_plan_usage(&kind, false, cx));
                    }
                });
                if polled.is_err() {
                    return;
                }
            }
        });
    }

    fn current_tab_state(&self, cx: &App) -> TabState {
        TabState {
            title: self.title(cx),
            working: self.is_working(cx),
            needs_input: self.subagent.is_none()
                && !self.session.read(cx).pending_questions().is_empty(),
        }
    }

    fn sync_tab(&mut self, cx: &mut Context<Self>) {
        let state = self.current_tab_state(cx);
        if self.tab_state.as_ref() != Some(&state) {
            self.tab_state = Some(state);
            cx.emit(ItemEvent::UpdateTab);
        }
    }

    fn schedule_search_refresh(&mut self, cx: &mut Context<Self>) {
        if self.search.is_empty() || self.search_refresh_pending {
            return;
        }
        self.search_refresh_pending = true;
        self._search_refresh = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_REFRESH_DELAY).await;
            this.update(cx, |this, cx| {
                this.search_refresh_pending = false;
                if !this.search.is_empty() {
                    cx.emit(workspace::searchable::SearchEvent::MatchesInvalidated);
                }
            })
            .ok();
        });
    }

    fn sync_answer_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        self.expanded_questions.retain(|id| {
            session
                .pending_questions()
                .iter()
                .flat_map(|pending| &pending.questions)
                .any(|question| &question.id == id)
        });
        let focus_was_in_question = self.question_focus.is_focused(window)
            || self
                .answer_editors
                .values()
                .any(|(editor, _)| editor.focus_handle(cx).is_focused(window));
        let has_question = !session.pending_questions().is_empty();
        let free_text: Vec<(String, bool, bool)> = session
            .pending_questions()
            .iter()
            .flat_map(|pending| &pending.questions)
            .filter(|question| question.options.is_empty() || question.accepts_typed_answer)
            .map(|question| {
                (
                    question.id.clone(),
                    question.options.is_empty(),
                    question.multi_select,
                )
            })
            .collect();
        self.answer_editors
            .retain(|question_id, _| free_text.iter().any(|(id, _, _)| id == question_id));
        if has_question && self.composer.focus_handle(cx).is_focused(window) {
            window.focus(&self.question_focus, cx);
        } else if !has_question && focus_was_in_question {
            window.focus(&self.composer.focus_handle(cx), cx);
        }
        for (question_id, standalone, multi_select) in free_text {
            if self.answer_editors.contains_key(&question_id) {
                continue;
            }
            let editor = cx.new(|cx| {
                let mut editor = Editor::auto_height(1, 6, window, cx);
                let (placeholder, font_size, line_height) = if standalone {
                    (ui_text::text!("Type your answer…"), 14., 22.75)
                } else {
                    (ui_text::text!("Something else"), 13.5, 20.)
                };
                editor.set_placeholder_text(&placeholder, window, cx);
                editor.set_text_style_refinement(TextStyleRefinement {
                    font_size: Some(ui(font_size).into()),
                    line_height: Some(ui(line_height).into()),
                    ..Default::default()
                });
                editor
            });
            let subscription = cx.subscribe(&editor, {
                let question_id = question_id.clone();
                move |this, editor, event: &EditorEvent, cx| {
                    if !matches!(event, EditorEvent::BufferEdited) {
                        return;
                    }
                    if !multi_select && !editor.read(cx).text(cx).trim().is_empty() {
                        this.selected_options.remove(&question_id);
                        this._auto_advance = Task::ready(());
                    }
                    cx.notify();
                }
            });
            self.answer_editors
                .insert(question_id, (editor, subscription));
        }
    }

    fn answer_labels(&self, question: &UserInputQuestion, cx: &App) -> Vec<String> {
        let mut labels = self
            .selected_options
            .get(&question.id)
            .cloned()
            .unwrap_or_default();
        if (labels.is_empty() || question.multi_select)
            && let Some((editor, _)) = self.answer_editors.get(&question.id)
        {
            let text = editor.read(cx).text(cx).trim().to_string();
            if !text.is_empty() {
                labels.push(text);
            }
        }
        labels
    }

    fn pin_default_settings(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let Some(models) = self.store.read(cx).models_discovered(session.kind()) else {
            return;
        };
        if session.settings().model.is_some() {
            if let Some(reasoning) = crate::session::reasoning_for_model(session.settings(), models)
            {
                self.session.update(cx, |session, cx| {
                    session.pin_settings(|settings| settings.reasoning = reasoning, cx)
                });
            }
            return;
        }
        let Some(model) = view::default_model(models).cloned() else {
            return;
        };
        self.session.update(cx, |session, cx| {
            session.pin_settings(
                |settings| {
                    settings.reasoning =
                        view::clamp_reasoning(settings.reasoning, &model.reasoning_levels);
                    settings.model = Some(model.id.clone());
                },
                cx,
            )
        });
    }

    pub fn session(&self) -> &Entity<AgentSession> {
        &self.session
    }

    pub fn is_subagent(&self) -> bool {
        self.subagent.is_some()
    }

    pub(crate) fn is_docked(&self) -> bool {
        self.docked
    }

    pub(crate) fn set_docked(&mut self, docked: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.docked = docked;
        if docked {
            self.close_side_pane(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn move_to_panel(
        &mut self,
        _: &MoveChatToPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.subagent.is_some() || self.docked {
            cx.propagate();
            return;
        }
        let Some(view) = self.this.upgrade() else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    crate::chat_panel::move_chat_to_panel(workspace, view, window, cx)
                })
                .log_err();
        });
    }

    pub(crate) fn move_to_tab(
        &mut self,
        _: &MoveChatToTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.docked {
            cx.propagate();
            return;
        }
        let Some(view) = self.this.upgrade() else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    crate::chat_panel::move_chat_to_tab(workspace, view, window, cx)
                })
                .log_err();
        });
    }

    fn entries<'a>(&self, cx: &'a App) -> &'a [Entry] {
        let session = self.session.read(cx);
        match &self.subagent {
            Some(subagent) => session
                .subagent(&subagent.id)
                .map_or(&[], |subagent| subagent.entries()),
            None => session.entries(),
        }
    }

    fn is_working(&self, cx: &App) -> bool {
        let session = self.session.read(cx);
        match &self.subagent {
            Some(subagent) => session.subagent_running(&subagent.id),
            None => session.is_working(),
        }
    }

    fn working_since(&self, cx: &App) -> Option<Instant> {
        let session = self.session.read(cx);
        match &self.subagent {
            Some(subagent) => session
                .subagent_running(&subagent.id)
                .then(|| {
                    session
                        .subagent(&subagent.id)
                        .map(|subagent| subagent.started_at())
                })
                .flatten(),
            None => session.working_since(),
        }
    }

    fn open_subagent(
        &mut self,
        id: String,
        call: &ToolCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subagent = SubagentRef {
            id,
            title: subagent_title(call),
        };
        match self.host.as_ref().and_then(|host| host.upgrade()) {
            Some(host) => host.update(cx, |host, cx| {
                host.open_subagent_in_side_pane(subagent, window, cx)
            }),
            None => self.open_subagent_in_side_pane(subagent, window, cx),
        }
    }

    fn open_subagent_in_tab(
        &mut self,
        subagent: SubagentRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.session.clone();
        let store = self.store.clone();
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    let existing = workspace.items_of_type::<ChatView>(cx).find(|view| {
                        let view = view.read(cx);
                        view.session == session
                            && view.subagent.as_ref().map(|open| &open.id) == Some(&subagent.id)
                    });
                    if let Some(view) = existing {
                        workspace.activate_item(&view, true, true, window, cx);
                        return;
                    }
                    let weak_workspace = cx.entity().downgrade();
                    let view = cx.new(|cx| {
                        ChatView::build(
                            session,
                            Some(subagent),
                            store,
                            project,
                            weak_workspace,
                            window,
                            cx,
                        )
                    });
                    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
                })
                .log_err();
        });
    }

    pub(crate) fn rename_chat(
        &mut self,
        _: &RenameChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.subagent.is_some() || self.rename_editor.is_some() {
            return;
        }
        let title = self.title(cx);
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(title, window, cx);
            editor.select_all(&Default::default(), window, cx);
            editor
        });
        let subscription = cx.subscribe_in(&editor, window, {
            let editor = editor.clone();
            move |_, _, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::Blurred) {
                    // Opening from a double-click briefly moves focus, so wait for it to settle.
                    let editor = editor.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        let current = this.rename_editor.as_ref() == Some(&editor);
                        if current && !editor.focus_handle(cx).is_focused(window) {
                            this.finish_renaming(true, window, cx);
                        }
                    });
                }
            }
        });
        window.focus(&editor.focus_handle(cx), cx);
        self.rename_editor = Some(editor);
        self._rename_subscription = Some(subscription);
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    fn finish_renaming(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.rename_editor.take() else {
            return;
        };
        self._rename_subscription = None;
        if save {
            let text = editor.read(cx).text(cx);
            let id = self.session.read(cx).metadata().id.clone();
            self.store
                .update(cx, |store, cx| store.rename_session(&id, text, cx));
        }
        if editor.focus_handle(cx).is_focused(window) {
            window.focus(&self.composer.focus_handle(cx), cx);
        }
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    pub(crate) fn title(&self, cx: &App) -> SharedString {
        if let Some(subagent) = &self.subagent {
            return subagent.title.clone();
        }
        crate::session::chat_title(self.session.read(cx).metadata(), cx)
    }

    pub(crate) fn editor_is_composing(editor: &Editor, cx: &App) -> bool {
        editor
            .text_highlights(HighlightKey::InputComposition, cx)
            .is_some_and(|(_, ranges)| !ranges.is_empty())
    }

    fn composer_is_composing(&self, cx: &App) -> bool {
        Self::editor_is_composing(self.composer.read(cx), cx)
    }

    pub(crate) fn set_inline_prompt(&self, prompt: String, window: &mut Window, cx: &mut App) {
        self.composer
            .update(cx, |input, cx| input.set_text(prompt, window, cx));
    }

    pub(crate) fn composer_focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }

    #[cfg(test)]
    pub(crate) fn attached_contexts(&self) -> &[EditorContextSnippet] {
        &self.attached_contexts
    }

    pub(crate) fn attach_context(
        &mut self,
        snippet: EditorContextSnippet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.attached_contexts.contains(&snippet) {
            self.attached_contexts.push(snippet);
        }
        window.focus(&self.composer.focus_handle(cx), cx);
        cx.notify();
    }

    pub(crate) fn remove_context_snippet(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attached_contexts.len() {
            self.attached_contexts.remove(index);
            cx.notify();
        }
    }

    pub(crate) fn compose_prompt_text(
        user_text: &str,
        snippets: &[EditorContextSnippet],
    ) -> String {
        if snippets.is_empty() {
            return user_text.to_string();
        }
        let context_block = snippets
            .iter()
            .map(EditorContextSnippet::format_for_prompt)
            .collect::<Vec<_>>()
            .join("\n\n");
        if user_text.trim().is_empty() {
            context_block
        } else {
            format!("{context_block}\n\n{user_text}")
        }
    }

    pub(crate) fn retry_turn(&mut self, user_index: usize, cx: &mut Context<Self>) {
        let (prompt, undelivered) = {
            let session = self.session.read(cx);
            if session.is_deleted() || session.is_working() || !session.provider_registered(cx) {
                return;
            }
            let Some(Entry::User {
                text,
                attachments,
                skills,
                undelivered,
                ..
            }) = session.entries().get(user_index)
            else {
                return;
            };
            (
                Prompt {
                    text: text.to_string(),
                    attachments: attachments.clone(),
                    skills: skills.clone(),
                },
                *undelivered,
            )
        };
        if undelivered {
            self.session.update(cx, |session, cx| {
                session.bind_native_project(&self.project);
                session.retry_undelivered(user_index, cx);
            });
        } else {
            self.session.update(cx, |session, cx| {
                session.bind_native_project(&self.project);
                session.send_message(prompt, cx);
            });
            self.glide_to_bottom(cx);
        }
    }

    fn send_and_interrupt(
        &mut self,
        _: &moon_actions::agent::SendAndInterrupt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let approval_pending = !self.session.read(cx).approvals.is_empty();
        if scene::approval_for_send_shortcut(approval_pending, self.composer_has_content(cx))
            == Some(scene::ApprovalChoice::AllowOnce)
        {
            self.respond_to_approval(scene::ApprovalChoice::AllowOnce, cx);
            return;
        }
        self.session
            .update(cx, |session, cx| session.interrupt_for_send(cx));
        self.send(&Send, window, cx);
    }

    fn composer_has_content(&self, cx: &App) -> bool {
        scene::send_enabled(
            &self.composer.read(cx).text(cx),
            self.attachments.len(),
            self.attached_contexts.len(),
            self.staging_count,
        )
    }

    fn composer_state(&self, cx: &App) -> scene::ComposerState {
        let session = self.session.read(cx);
        match self.store.read(cx).model_discovery_failure(session.kind()) {
            Some(agent_spi::CatalogFailureCode::AuthRequired) => scene::ComposerState::NeedsSignIn,
            Some(agent_spi::CatalogFailureCode::MissingExecutable) => {
                scene::ComposerState::NotInstalled
            }
            _ if session.run_failed() && !session.is_working() => {
                scene::ComposerState::SessionEnded
            }
            _ if self.reading => scene::ComposerState::Reading,
            _ => scene::ComposerState::Ready,
        }
    }

    fn sync_composer_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_queued.is_some() || self.dictation_active() {
            return;
        }
        let agent_name = agent_spi::agent_registry(cx).display_name(self.session.read(cx).kind());
        let placeholder = scene::composer_placeholder(self.composer_state(cx), &agent_name);
        if placeholder != self.composer_placeholder {
            self.composer_placeholder = placeholder.clone();
            self.composer.update(cx, |editor, cx| {
                editor.set_placeholder_text(&placeholder, window, cx)
            });
        }
    }

    pub(crate) fn fill_composer(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composer.update(cx, |editor, cx| {
            editor.set_text(text, window, cx);
            editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
        });
        let focus_handle = self.composer.focus_handle(cx);
        window.focus(&focus_handle, cx);
        cx.notify();
    }

    fn send(&mut self, _: &Send, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.read(cx).is_deleted()
            || self.staging_count > 0
            || self.composer_is_composing(cx)
        {
            return;
        }
        let text = self.composer.read(cx).text(cx);
        if text.trim().is_empty()
            && self.attachments.is_empty()
            && self.attached_contexts.is_empty()
        {
            if self.editing_queued.is_some() {
                self.cancel_queued_edit(window, cx);
            } else {
                self.steer_newest_queued(cx);
            }
            return;
        }
        if self.attachments.is_empty()
            && self.attached_contexts.is_empty()
            && self.editing_queued.is_none()
            && let Some(command) = app_command_for_text(&text, &self.command_items(cx))
        {
            self.composer
                .update(cx, |editor, cx| editor.clear(window, cx));
            self.run_app_command(command, window, cx);
            return;
        }
        if self.editing_queued.is_none() && !self.session.read(cx).provider_registered(cx) {
            return;
        }
        self.composer
            .update(cx, |editor, cx| editor.clear(window, cx));
        if self.attachments.is_empty()
            && self.attached_contexts.is_empty()
            && self.editing_queued.is_none()
            && self.redirect_hidden_command(&text, window, cx)
        {
            return;
        }
        if self.attachments.is_empty()
            && self.attached_contexts.is_empty()
            && self.editing_queued.is_none()
            && let Some((contribution_id, arguments)) =
                contributed_command_for_text(&text, &self.command_items(cx))
        {
            self.run_contributed_command(contribution_id, arguments, cx);
            return;
        }
        let attached_contexts = std::mem::take(&mut self.attached_contexts);
        let skills = std::mem::take(&mut self.composer_skills)
            .into_iter()
            .filter(|skill| text.contains(&format!("${}", skill.name)))
            .collect();
        let prompt = Prompt {
            text: Self::compose_prompt_text(&text, &attached_contexts),
            attachments: std::mem::take(&mut self.attachments),
            skills,
        };
        self.attachment_error = None;
        if self.editing_queued.is_some() {
            self.save_queued_edit(prompt, window, cx);
            return;
        }
        self.send_prompt(prompt, window, cx);
    }

    pub(crate) fn send_prompt(
        &mut self,
        prompt: Prompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let branch = current_branch(&self.project, cx);
        self.session.update(cx, |session, cx| {
            session.bind_native_project(&self.project);
            session.set_branch(branch);
            session.send_message(prompt, cx);
        });
        self.glide_to_bottom(cx);
        if std::mem::take(&mut self.reading) {
            self.start_lookups(cx);
            self.leave_history(window, cx);
        }
    }

    /// Sends what a plugin's or extension's slash command expands to, or shows why it failed.
    fn run_contributed_command(
        &mut self,
        contribution_id: agent_spi::ContributionId,
        arguments: String,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = agent_spi::slash_command_registry(cx).get(&contribution_id) else {
            return;
        };
        let working_directory = Some(self.session.read(cx).metadata().cwd.clone());
        let expansion =
            cx.background_spawn(async move { provider.run(arguments, working_directory).await });
        self.contributed_command = cx.spawn(async move |this, cx| {
            let expansion = expansion.await;
            this.update(cx, |this, cx| match expansion {
                Ok(text) => {
                    let prompt = Prompt {
                        text,
                        attachments: Vec::new(),
                        skills: Vec::new(),
                    };
                    this.session.update(cx, |session, cx| {
                        session.bind_native_project(&this.project);
                        session.send_message(prompt, cx);
                    });
                    this.glide_to_bottom(cx);
                }
                Err(error) => {
                    let message = ui_text::text!(
                        "/{name} failed: {error}",
                        name = contribution_id.name,
                        error = format!("{error:#}")
                    )
                    .to_string();
                    this.workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_toast(
                                workspace::Toast::new(
                                    workspace::notifications::NotificationId::unique::<ChatView>(),
                                    message,
                                ),
                                cx,
                            )
                        })
                        .ok();
                }
            })
            .ok();
        });
    }

    fn glide_to_bottom(&mut self, cx: &mut Context<Self>) {
        let start = self.scroll_top();
        self._glide = cx.spawn(async move |this, cx| {
            let frames = (GLIDE.as_millis() / GLIDE_FRAME.as_millis()).max(1) as u32;
            for frame in 1..=frames {
                cx.background_executor().timer(GLIDE_FRAME).await;
                let progress = ease_out_quint()(frame as f32 / frames as f32);
                let still_open = this.update(cx, |this, cx| {
                    let target = this.list.max_offset_for_scrollbar().y;
                    let y = start + (target - start) * progress;
                    this.list.set_offset_from_scrollbar(point(px(0.), -y));
                    cx.notify();
                });
                if still_open.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                this.list.set_follow_mode(FollowMode::Tail);
                cx.notify();
            })
            .ok();
        });
    }

    fn steer_newest_queued(&mut self, cx: &mut Context<Self>) {
        let newest = self.session.read(cx).queue().last().map(|queued| queued.id);
        if let Some(id) = newest {
            self.session
                .update(cx, |session, cx| session.steer_queued(id, cx));
        }
    }

    fn stop(&mut self, _: &Stop, _: &mut Window, cx: &mut Context<Self>) {
        self.session.update(cx, |session, cx| session.stop(cx));
    }

    // A tail-following list reports its anchor past the end, so clamp to the real maximum.
    fn scroll_top(&self) -> Pixels {
        (-self.list.scroll_px_offset_for_scrollbar().y).min(self.list.max_offset_for_scrollbar().y)
    }

    fn update_scroll_state(&mut self) {
        let distance = if self.list.is_following_tail() {
            0.
        } else {
            f32::from(self.list.max_offset_for_scrollbar().y - self.scroll_top()).max(0.)
        };
        if distance > SCROLL_BUTTON_THRESHOLD {
            self.show_scroll_button = true;
        } else if distance <= AT_BOTTOM {
            self.show_scroll_button = false;
        }
    }

    fn copy(&mut self, key: SharedString, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_done(key, COPIED_FEEDBACK, cx);
    }

    /// Scrolls to a saved message, looking it up by its text if the chat has changed since.
    pub(crate) fn reveal_message(
        &mut self,
        entry: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_transcript(cx);
        let count = self.entries(cx).len();
        let Some(target) = std::iter::once(entry)
            .chain(0..count)
            .find(|index| self.saved_text_at(*index, cx).as_deref() == Some(text))
        else {
            return false;
        };
        let Some(turn) = self.transcript.turn_for_entry(target) else {
            return false;
        };
        self.list.pause_following_tail();
        self.list.scroll_to(gpui::ListOffset {
            item_ix: self.transcript.turn_rows(turn).start,
            offset_in_item: px(0.),
        });
        if matches!(self.entries(cx).get(target), Some(Entry::User { .. })) {
            self.expanded_users.insert(target);
        }
        self.revealed_turn = Some(turn);
        self._revealed_reset = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REVEALED_HIGHLIGHT).await;
            this.update(cx, |this, cx| {
                this.revealed_turn = None;
                cx.notify();
            })
            .ok();
        });
        cx.notify();
        true
    }

    fn saved_text_at(&self, entry: usize, cx: &App) -> Option<String> {
        let entries = self.entries(cx);
        match entries.get(entry)? {
            Entry::User { text, .. } => Some(text.to_string()),
            Entry::Assistant { .. } => {
                let turn = self
                    .transcript
                    .turns
                    .get(self.transcript.turn_for_entry(entry)?)?;
                (turn.first_reply == Some(entry))
                    .then(|| CopySource::Messages(turn.items.clone()).text(self, cx))
            }
            _ => None,
        }
    }

    fn show_done(&mut self, key: SharedString, duration: Duration, cx: &mut Context<Self>) {
        self.copied = Some(key.clone());
        self._copied_reset = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            this.update(cx, |this, cx| {
                if this.copied.as_ref() == Some(&key) {
                    this.copied = None;
                    cx.notify();
                }
            })
            .ok();
        });
        cx.notify();
    }
}

impl ChatView {
    fn key_context(&self) -> KeyContext {
        let mut context = KeyContext::default();
        context.add("AgentChat");
        context
    }

    /// While a request is pending the root also answers the `ToolRow && approval` bindings, so
    /// ⌘⇧⌫ denies from the composer without moving focus.
    fn root_key_context(&self, cx: &App) -> KeyContext {
        let mut context = self.key_context();
        if !self.session.read(cx).approvals.is_empty() {
            context.add("ToolRow");
            context.add("approval");
        }
        context
    }

    fn gutter(&self) -> f32 {
        if self.docked { SPACE_LG } else { SIDE_GUTTER }
    }

    fn first_row_inset(&self) -> f32 {
        if self.subagent.is_some() {
            SPACE_LG
        } else {
            SPACE_LG + FIRST_ROW_BREATHING_ROOM
        }
    }

    fn begin_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .hovered_row
            .is_some_and(|row| !self.painted_rows.borrow().contains_key(&row))
        {
            self.hovered_row = None;
        }
        self.painted_rows.borrow_mut().clear();
        self.frame_message_style = None;
        self.ensure_background_tick(cx);
        if !self.has_rendered {
            self.has_rendered = true;
            self.scanned_entries = 0;
            self.scanned_tail = None;
            if self.subagent.is_none() && !self.reading {
                self.start_lookups(cx);
            }
        }
        self.sync_transcript(cx);
        if self.subagent.is_none() {
            self.sync_composer_placeholder(window, cx);
        }
        self.update_scroll_state();
        self.refresh_diagrams(cx);
        self.release_dropped_diagram_images(window, cx);
        self.observe_todo(cx);
        self.images
            .update(cx, |images, cx| images.start_frame(window, cx));
    }

    fn render_transcript(&self, cx: &Context<Self>) -> impl IntoElement {
        let container = self.container_bounds.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .when(self.docked && self.side_pane.is_none(), |this| {
                this.bg(cx.theme().colors().editor_background)
            })
            .child(
                canvas(
                    move |bounds, _, _| container.set(Some(bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                list(
                    self.list.clone(),
                    cx.processor(|this, row_index, window, cx| {
                        this.render_row(row_index, window, cx)
                    }),
                )
                .size_full(),
            )
            .when(self.show_scroll_button, |this| {
                this.child(self.render_scroll_button(cx))
            })
            .children(self.render_outline(cx))
    }

    fn render_subagent(&self, cx: &Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .key_context("AgentChat")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .when(self.side_pane.is_none(), |root| {
                root.bg(cx.theme().colors().panel_background)
            })
            .child(self.track_root_bounds())
            .children(self.render_lightbox(cx))
            .children(self.render_link_menu());
        if self.entries(cx).is_empty() {
            let message = if self.is_working(cx) {
                ui_text::text!("Waiting for the subagent…")
            } else {
                ui_text::text!("This subagent has no recorded activity.")
            };
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(ui(13.))
                    .text_color(cx.theme().colors().text_muted)
                    .child(message),
            );
        }
        root.child(self.render_with_side_pane(self.render_transcript(cx).into_any_element(), cx))
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.begin_frame(window, cx);
        if self.subagent.is_none()
            && window.is_window_active()
            && self.session.read(cx).metadata().unseen
        {
            let session = self.session.clone();
            cx.defer(move |cx| session.update(cx, |session, cx| session.mark_seen(cx)));
        }
        if self.subagent.is_some() {
            return self.render_subagent(cx).into_any_element();
        }
        let session = self.session.read(cx);
        let is_new_chat = session.entries().is_empty() && !session.is_working();
        let pending = session
            .pending_questions()
            .first()
            .map(|pending| pending.id().to_string());
        let drop_highlight = cx.theme().colors().drop_target_background;
        let root = v_flex()
            .key_context(self.root_key_context(cx))
            .relative()
            .size_full()
            .when(self.side_pane.is_none(), |root| {
                root.bg(cx.theme().colors().panel_background)
            })
            .child(self.track_root_bounds())
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drop_highlight))
            .drag_over::<DraggedSelection>(move |style, _, _, _| style.bg(drop_highlight))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.drop_external_paths(paths, window, cx)
            }))
            .on_drop(
                cx.listener(|this, selection: &DraggedSelection, window, cx| {
                    let paths = this.selection_paths(selection, cx);
                    this.drop_paths(paths, window, cx)
                }),
            )
            .children(self.render_lightbox(cx))
            .children(self.render_link_menu())
            .on_action(cx.listener(Self::send))
            .on_action(cx.listener(Self::send_and_interrupt))
            .on_action(cx.listener(Self::allow_once))
            .on_action(cx.listener(Self::allow_always))
            .on_action(cx.listener(Self::deny))
            .on_action(cx.listener(Self::stop))
            .on_action(cx.listener(Self::submit_answer))
            .on_action(cx.listener(Self::select_previous_command))
            .on_action(cx.listener(Self::select_next_command))
            .on_action(cx.listener(Self::accept_command))
            .on_action(cx.listener(Self::dismiss_commands))
            .on_action(cx.listener(Self::toggle_dictation))
            .on_action(cx.listener(Self::rename_chat))
            .on_action(cx.listener(Self::move_to_panel))
            .on_action(cx.listener(Self::move_to_tab))
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, cx| {
                this.dictation_key_up(event, cx)
            }));
        if is_new_chat {
            let new_chat = self.render_new_chat(window, cx).into_any_element();
            return root
                .child(self.render_with_side_pane(new_chat, cx))
                .into_any_element();
        }
        let composer_area = match pending.and_then(|id| {
            self.session
                .read(cx)
                .pending_questions()
                .iter()
                .find(|pending| pending.id() == id)
                .map(|pending| self.render_question_panel(pending, cx))
        }) {
            Some(panel) => panel,
            None => self.render_pill(window, cx),
        };
        let chat = v_flex()
            .size_full()
            .child(self.render_transcript(cx))
            .child(
                h_flex().w_full().justify_center().child(
                    v_flex()
                        .w_full()
                        .max_w(px(COMPOSER_WIDTH))
                        .px(px(12.))
                        .pb(px(12.))
                        .child(self.render_status_strip(cx))
                        .children(self.render_changes_card(cx))
                        .children(self.render_approval(cx))
                        .children(self.render_provider_issue(cx))
                        .children(self.render_todo_panel(cx))
                        .children(self.render_queue_panel(cx))
                        .children(self.render_reading_notice(cx))
                        .children(self.render_usage_notice(cx))
                        .child(composer_area),
                ),
            );
        root.child(self.render_with_side_pane(chat.into_any_element(), cx))
            .into_any_element()
    }
}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.subagent.is_some() {
            return self.focus_handle.clone();
        }
        if !self.session.read(cx).pending_questions().is_empty() {
            return self.question_focus.clone();
        }
        self.composer.focus_handle(cx)
    }
}

impl EventEmitter<ItemEvent> for ChatView {}

impl Item for ChatView {
    type Event = ItemEvent;

    fn tab_content(&self, params: TabContentParams, _: &Window, cx: &App) -> AnyElement {
        let session = self.session.read(cx);
        let needs_input = self.subagent.is_none() && !session.pending_questions().is_empty();
        let is_working = self.is_working(cx);
        let renaming = self.rename_editor.is_some();
        let this = self.this.clone();
        h_flex()
            .min_w_0()
            .gap_1()
            // A background tab's chat isn't rendered, so the tab itself receives the rename.
            .when(!params.selected, |this| {
                this.track_focus(&Focusable::focus_handle(self, cx))
            })
            .on_action({
                let this = this.clone();
                move |action: &RenameChat, window, cx| {
                    this.update(cx, |this, cx| this.rename_chat(action, window, cx))
                        .ok();
                }
            })
            .on_action({
                let this = this.clone();
                move |action: &MoveChatToPanel, window, cx| {
                    this.update(cx, |this, cx| this.move_to_panel(action, window, cx))
                        .ok();
                }
            })
            .on_action(move |action: &MoveChatToTab, window, cx| {
                this.update(cx, |this, cx| this.move_to_tab(action, window, cx))
                    .ok();
            })
            .child(
                div()
                    .relative()
                    .min_w_0()
                    .child(
                        Label::new(self.title(cx))
                            .truncate()
                            .color(params.text_color())
                            .when(renaming, |this| this.alpha(0.)),
                    )
                    .when_some(self.rename_editor.clone(), |this, editor| {
                        let confirm = self.this.clone();
                        let cancel = self.this.clone();
                        this.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .child(editor)
                                .on_action(move |_: &menu::Confirm, window, cx| {
                                    confirm
                                        .update(cx, |this, cx| {
                                            this.finish_renaming(true, window, cx)
                                        })
                                        .ok();
                                })
                                .on_action(move |_: &menu::Cancel, window, cx| {
                                    cancel
                                        .update(cx, |this, cx| {
                                            this.finish_renaming(false, window, cx)
                                        })
                                        .ok();
                                }),
                        )
                    }),
            )
            .when(needs_input, |this| {
                this.child(crate::orbit::scene::needs_you_dot(cx))
            })
            .when(!needs_input && is_working, |this| {
                this.child(agent_loader("agent-chat-tab-working", 12.))
            })
            .into_any_element()
    }

    fn tab_content_text(&self, _detail: usize, cx: &App) -> SharedString {
        self.title(cx)
    }

    fn tab_extra_context_menu_actions(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Vec<(SharedString, Box<dyn gpui::Action>)> {
        if self.subagent.is_some() {
            return Vec::new();
        }
        let move_action: (SharedString, Box<dyn gpui::Action>) = if self.docked {
            (ui_text::text!("Open in Tab"), Box::new(MoveChatToTab))
        } else {
            (
                ui_text::text!("Move to Side Panel"),
                Box::new(MoveChatToPanel),
            )
        };
        vec![
            (ui_text::text!("Rename"), Box::new(RenameChat)),
            move_action,
        ]
    }

    fn tab_icon(&self, _: &Window, cx: &App) -> Option<Icon> {
        if self.subagent.is_some() {
            return Some(Icon::new(IconName::AgentBot));
        }
        Some(agent_icon(self.session.read(cx).kind(), cx))
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        let kind = if self.subagent.is_some() {
            ui_text::text!("Subagent")
        } else {
            agent_spi::agent_registry(cx).display_name(self.session.read(cx).kind())
        };
        Some(format!("{kind} · {}", self.title(cx)).into())
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn show_toolbar(&self) -> bool {
        true
    }

    fn handle_drop(
        &self,
        active_pane: &workspace::Pane,
        dropped: &dyn std::any::Any,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if self.subagent.is_some() {
            return false;
        }
        let paths = self.dropped_paths(dropped, cx);
        let has_image = paths
            .iter()
            .any(|path| attachments::is_attachable_image(path));
        // Drops on a pane edge split the pane, unless they carry an image to attach.
        if paths.is_empty() || (active_pane.drag_split_direction().is_some() && !has_image) {
            return false;
        }
        // The pane calls this while it is already updating the chat.
        let this = self.this.clone();
        window.defer(cx, move |window, cx| {
            this.update(cx, |chat, cx| chat.drop_paths(paths, window, cx))
                .log_err();
        });
        true
    }

    fn claims_drop(&self, dragged: &dyn std::any::Any, cx: &App) -> bool {
        self.subagent.is_none()
            && self
                .dropped_paths(dragged, cx)
                .iter()
                .any(|path| attachments::is_attachable_image(path))
    }

    fn as_searchable(
        &self,
        handle: &Entity<Self>,
        _: &App,
    ) -> Option<Box<dyn workspace::searchable::SearchableItemHandle>> {
        Some(Box::new(handle.clone()))
    }
}

impl EventEmitter<workspace::searchable::SearchEvent> for ChatView {}

#[cfg(test)]
mod composer_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod context_tests {
    use super::*;
    use crate::session::tests::new_store;
    use gpui::{EntityInputHandler as _, KeyBinding, TestAppContext};
    use project::FakeFs;

    #[test]
    fn context_snippet_formats_labels_and_code_fences_safely() {
        let single_line = EditorContextSnippet {
            display_path: "src/main.rs".into(),
            full_path: Some(std::path::PathBuf::from("/repo/src/main.rs")),
            start_line: 42,
            end_line: 42,
            selected_text: None,
        };
        assert_eq!(single_line.chip_label().as_ref(), "main.rs:42");
        assert_eq!(single_line.full_display_label().as_ref(), "src/main.rs:42");
        assert_eq!(single_line.format_for_prompt(), "Context: `src/main.rs:42`");

        let with_backticks = EditorContextSnippet {
            display_path: "docs/notes.md".into(),
            full_path: Some(std::path::PathBuf::from("/repo/docs/notes.md")),
            start_line: 118,
            end_line: 132,
            selected_text: Some("```rust\nlet x = 1;\n```".to_string()),
        };
        assert_eq!(with_backticks.chip_label().as_ref(), "notes.md:118-132");
        assert_eq!(
            with_backticks.format_for_prompt(),
            "Context: `docs/notes.md:118-132`\n````markdown\n```rust\nlet x = 1;\n```\n````"
        );
    }

    #[test]
    fn cap_snippet_text_preserves_unicode_and_caps_large_selections() {
        assert_eq!(cap_snippet_text("   \n\t  ", 100, 10), None);
        let vietnamese = "Tiếng Việt có dấu\nDòng thứ hai";
        assert_eq!(
            cap_snippet_text(vietnamese, 100, 10).as_deref(),
            Some(vietnamese)
        );

        let many_lines = (1..=10)
            .map(|line| format!("dòng {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let capped_lines = cap_snippet_text(&many_lines, 1_000, 3).expect("capped by lines");
        assert_eq!(capped_lines, "dòng 1\ndòng 2\ndòng 3\n… (truncated)");

        let capped_chars = cap_snippet_text("Tiếng Việt dài", 5, 10).expect("capped by chars");
        assert_eq!(capped_chars, "Tiếng\n… (truncated)");
    }

    #[test]
    fn compose_prompt_text_prepends_context_and_handles_empty_user_message() {
        let snippet = EditorContextSnippet {
            display_path: "src/lib.rs".into(),
            full_path: None,
            start_line: 10,
            end_line: 12,
            selected_text: Some("pub fn greet() {}".to_string()),
        };
        assert_eq!(
            ChatView::compose_prompt_text("Explain this", std::slice::from_ref(&snippet)),
            "Context: `src/lib.rs:10-12`\n```rust\npub fn greet() {}\n```\n\nExplain this"
        );
        assert_eq!(
            ChatView::compose_prompt_text("   ", &[snippet]),
            "Context: `src/lib.rs:10-12`\n```rust\npub fn greet() {}\n```"
        );
    }

    #[test]
    fn error_classifier_differentiates_auth_missing_executable_and_run_errors() {
        assert_eq!(
            transcript_rows::classify_error_notice("HTTP 401: not logged in"),
            transcript_rows::ErrorKind::AuthRequired
        );
        assert_eq!(
            transcript_rows::classify_error_notice("spawn ENOENT: executable not found"),
            transcript_rows::ErrorKind::MissingExecutable
        );
        assert_eq!(
            transcript_rows::classify_error_notice("connection reset by peer"),
            transcript_rows::ErrorKind::RunOrNetwork
        );
    }

    #[test]
    fn error_card_offers_at_most_two_actions_and_leads_with_the_way_forward() {
        use transcript_rows::{ErrorCardAction, ErrorSituation, error_card_actions};

        assert_eq!(
            error_card_actions(
                ErrorSituation::Crashed { exit_code: Some(1) },
                true,
                false,
                false
            ),
            [ErrorCardAction::RestartSession, ErrorCardAction::ViewLog]
        );
        assert_eq!(
            error_card_actions(
                ErrorSituation::Crashed { exit_code: None },
                false,
                false,
                false
            ),
            [ErrorCardAction::OpenSettings, ErrorCardAction::ViewLog]
        );
        assert_eq!(
            error_card_actions(ErrorSituation::MissingExecutable, true, true, true),
            [ErrorCardAction::OpenSettings, ErrorCardAction::HowToInstall]
        );
        assert_eq!(
            error_card_actions(ErrorSituation::MissingExecutable, true, true, false),
            [ErrorCardAction::OpenSettings, ErrorCardAction::Retry]
        );
        assert_eq!(
            error_card_actions(ErrorSituation::AuthRequired, true, true, false),
            [ErrorCardAction::Retry, ErrorCardAction::OpenSettings]
        );
        assert_eq!(
            error_card_actions(ErrorSituation::RunOrNetwork, true, true, false),
            [ErrorCardAction::Retry]
        );
        assert_eq!(
            error_card_actions(ErrorSituation::RunOrNetwork, true, false, false),
            [ErrorCardAction::OpenSettings]
        );
        assert_eq!(
            error_card_actions(ErrorSituation::Offline, false, false, true),
            [ErrorCardAction::OpenSettings]
        );
    }

    #[gpui::test]
    async fn context_snippets_attach_deduplicate_dismiss_and_clear_on_send(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
            let composer = Some("AgentComposer > Editor");
            cx.bind_keys([KeyBinding::new("enter", Send, composer)]);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(
                plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
                directory.path().to_path_buf(),
                cx,
            )
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project,
                WeakEntity::new_invalid(),
                window,
                cx,
            )
        });

        let first = EditorContextSnippet {
            display_path: "src/app.rs".into(),
            full_path: Some(std::path::PathBuf::from("/proj/src/app.rs")),
            start_line: 118,
            end_line: 132,
            selected_text: Some("fn run() {}".to_string()),
        };
        let second = EditorContextSnippet {
            display_path: "src/util.rs".into(),
            full_path: Some(std::path::PathBuf::from("/proj/src/util.rs")),
            start_line: 5,
            end_line: 5,
            selected_text: None,
        };

        view.update_in(cx, |view, window, cx| {
            view.attach_context(first.clone(), window, cx);
            view.attach_context(first.clone(), window, cx);
            view.attach_context(second.clone(), window, cx);
            assert_eq!(view.attached_contexts.len(), 2);
            assert!(view.composer.focus_handle(cx).is_focused(window));
        });
        session.read_with(cx, |session, _| {
            assert!(
                session.entries().is_empty(),
                "attaching context must not auto-send"
            );
        });

        view.update(cx, |view, cx| {
            view.remove_context_snippet(0, cx);
            assert_eq!(view.attached_contexts, vec![second.clone()]);
        });

        view.update_in(cx, |view, window, cx| {
            view.composer.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "Giải thích hàm này", window, cx);
            });
        });
        cx.simulate_keystrokes("enter");

        view.read_with(cx, |view, cx| {
            assert!(view.attached_contexts.is_empty());
            assert!(view.composer.read(cx).text(cx).is_empty());
        });
        session.read_with(cx, |session, _| {
            let sent = session
                .entries()
                .iter()
                .find_map(|entry| match entry {
                    Entry::User { text, .. } => Some(text.as_ref()),
                    _ => None,
                })
                .expect("user entry sent");
            assert!(sent.contains("Context: `src/util.rs:5`"));
            assert!(sent.ends_with("Giải thích hàm này"));
        });
    }
}
