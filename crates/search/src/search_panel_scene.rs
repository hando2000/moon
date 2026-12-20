//! The elements of the sidebar Search panel, shared by the live panel and the
//! `SearchPanel` design-card previews so both draw from the same code.

use std::{ops::Range, rc::Rc};

use gpui::{
    Action, AnyElement, App, ClickEvent, FocusHandle, FontWeight, HighlightStyle, Hsla, Pixels,
    SharedString, StrikethroughStyle, StyledText, Window, div, px,
};
use settings::Settings as _;
use theme_settings::ThemeSettings;
use ui::{
    ButtonLike, ButtonSize, EmptyState, IconButton, IconButtonShape, InlineNotice, Kbd, LinkText,
    NoticeKind, PhaseLoader, PhaseLoaderVariant, SidebarFooter, SidebarPanelHeader, Tooltip,
    VisibleOnHover, overline_label, prelude::*,
};

use crate::{
    ReplaceAll, SearchOptions, ToggleCaseSensitive, ToggleIncludeIgnored, ToggleRegex,
    ToggleReplace, ToggleWholeWord,
};

/// The sidebar widens to this while Search is open (spec 11 §3).
pub const SEARCH_PANEL_WIDTH: Pixels = px(320.0);
/// Replace all over more files than this asks first.
pub const REPLACE_CONFIRM_FILE_THRESHOLD: usize = 50;
/// The project search stops after this many matches.
pub const SEARCH_RESULT_CAP: usize = 10_000;

const QUERY_FIELD_HEIGHT: Pixels = px(28.0);
const FILTER_FIELD_HEIGHT: Pixels = px(24.0);
const META_LINE_HEIGHT: Pixels = px(22.0);
pub(crate) const FILE_ROW_HEIGHT: Pixels = px(24.0);
pub(crate) const MATCH_ROW_HEIGHT: Pixels = px(22.0);
const CELL_HEIGHT: f32 = 430.0;

pub type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// What dispatches the panel's actions. Live controls dispatch on the panel's focus handle so the
/// action reaches the panel even when focus sits elsewhere; previews pass `None`.
#[derive(Clone, Default)]
pub struct ActionTarget(Option<FocusHandle>);

impl ActionTarget {
    pub fn new(focus_handle: FocusHandle) -> Self {
        Self(Some(focus_handle))
    }

    pub fn preview() -> Self {
        Self(None)
    }

    fn on_click(
        &self,
        action: Box<dyn Action>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let focus_handle = self.0.clone();
        move |_, window, cx| {
            if let Some(focus_handle) = &focus_handle {
                focus_handle.dispatch_action(action.as_ref(), window, cx);
            }
        }
    }

    fn tooltip(
        &self,
        title: SharedString,
        action: Box<dyn Action>,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
        let focus_handle = self.0.clone();
        move |window, cx| match &focus_handle {
            Some(focus_handle) => {
                Tooltip::for_action_in(title.clone(), action.as_ref(), focus_handle, cx)
            }
            None => Tooltip::text(title.clone())(window, cx),
        }
    }
}

/// Opens the Moon Bar in Ask mode: the panel never runs an agent on its own.
pub fn ask_agent_action() -> Box<dyn Action> {
    Box::new(moon_actions::moon_bar::Toggle {
        mode: Some(moon_actions::moon_bar::MoonBarMode::Ask),
    })
}

/// How far the search behind the panel has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchProgress {
    Idle,
    Streaming,
    /// Results are arriving but the project index is still being built.
    WaitingForScan,
}

impl SearchProgress {
    pub fn is_running(self) -> bool {
        self != Self::Idle
    }
}

/// "12,480": thousands separated by commas, as the card writes counts.
pub fn format_count(count: usize) -> String {
    let digits = count.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(digit);
    }
    formatted
}

fn plural(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{} {plural}", format_count(count))
    }
}

/// The meta line above the results ("24 results in 6 files", "9 results in 2 files so far…").
pub fn results_summary(
    match_count: usize,
    file_count: usize,
    progress: SearchProgress,
    limit_reached: bool,
    replacing: bool,
) -> String {
    let files = plural(file_count, "file", "files");
    if replacing {
        return format!("Replace {} in {files}", format_count(match_count));
    }
    let results = if limit_reached {
        format!(
            "{}+ results",
            format_count(match_count.max(SEARCH_RESULT_CAP))
        )
    } else {
        plural(match_count, "result", "results")
    };
    match progress {
        SearchProgress::Streaming => format!("{results} in {files} so far…"),
        SearchProgress::WaitingForScan => format!("{results} in {files} so far"),
        SearchProgress::Idle => format!("{results} in {files}"),
    }
}

/// "Type to search 12,480 files · ⌘⇧F".
pub fn empty_query_subtitle(total_files: usize) -> String {
    if total_files == 0 {
        "Type to search · ⌘⇧F".to_string()
    } else {
        format!(
            "Type to search {} · ⌘⇧F",
            plural(total_files, "file", "files")
        )
    }
}

pub fn no_results_message(query: &str, total_files: usize) -> String {
    if total_files == 0 {
        format!("No matches for “{query}”. Check spelling or include ignored files.")
    } else {
        format!(
            "No matches for “{query}” in {}. Check spelling or include ignored files.",
            plural(total_files, "file", "files")
        )
    }
}

pub fn searching_footer_text(searched_files: Option<usize>, total_files: usize) -> String {
    match searched_files {
        Some(searched) => format!(
            "Searching {} of {} files",
            format_count(searched),
            format_count(total_files)
        ),
        None if total_files == 0 => "Searching…".to_string(),
        None => format!("Searching {}…", plural(total_files, "file", "files")),
    }
}

pub fn index_banner_text(percent: Option<u8>) -> String {
    match percent {
        Some(percent) => {
            format!("Still mapping this project ({percent}%). Results may be incomplete.")
        }
        None => "Still mapping this project. Results may be incomplete.".to_string(),
    }
}

pub fn unreadable_banner_text(count: usize) -> String {
    if count == 1 {
        "1 file couldn't be read (permission denied).".to_string()
    } else {
        format!(
            "{} files couldn't be read (permission denied).",
            format_count(count)
        )
    }
}

pub fn replace_confirm_title(match_count: usize, file_count: usize) -> String {
    format!(
        "Replace {} in {}?",
        plural(match_count, "match", "matches"),
        plural(file_count, "file", "files")
    )
}

pub fn replaced_toast_text(match_count: usize, file_count: usize) -> String {
    format!(
        "Replaced {} in {}.",
        plural(match_count, "match", "matches"),
        plural(file_count, "file", "files")
    )
}

pub fn replace_needs_confirmation(file_count: usize) -> bool {
    file_count > REPLACE_CONFIRM_FILE_THRESHOLD
}

/// Turns a regex parse error into "Unclosed group at position 4: back(off".
pub fn describe_regex_error(query: &str, error: &str) -> String {
    let error = error.trim();
    let Some(rest) = error.strip_prefix("Parsing error at position ") else {
        return error.to_string();
    };
    let Some((position, kind)) = rest.split_once(": ") else {
        return error.to_string();
    };
    if kind == "Opening parenthesis without closing parenthesis" {
        // The parser reports where it gave up (the end); the open paren is what needs fixing.
        let position = unclosed_group_position(query)
            .map(|position| position.to_string())
            .unwrap_or_else(|| position.to_string());
        return format!("Unclosed group at position {position}: {query}");
    }
    format!("{kind} at position {position}: {query}")
}

/// The character index of the first `(` that is never closed, skipping escapes and classes.
fn unclosed_group_position(query: &str) -> Option<usize> {
    let mut open_groups = Vec::new();
    let mut in_class = false;
    let mut escaped = false;
    for (index, character) in query.chars().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            '(' if !in_class => open_groups.push(index),
            ')' if !in_class => {
                open_groups.pop();
            }
            _ => {}
        }
    }
    open_groups.first().copied()
}

/// Include globs for a search scoped to `directory`: the scope alone, or each include pattern
/// nested under it, so the scope narrows the include filter instead of widening it.
pub fn scoped_include_patterns(
    directory: Option<&str>,
    include_patterns: &[String],
) -> Vec<String> {
    let Some(directory) = directory.filter(|directory| !directory.is_empty()) else {
        return include_patterns.to_vec();
    };
    let directory = directory.trim_end_matches(['/', '\\']);
    if include_patterns.is_empty() {
        return vec![directory.to_string()];
    }
    include_patterns
        .iter()
        .map(|pattern| format!("{directory}/{}", pattern.trim_start_matches("./")))
        .collect()
}

/// Header controls change with the state: the menu alone before a query, Stop while searching,
/// refresh and collapse once results are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderMode {
    EmptyQuery,
    Searching,
    Results { all_collapsed: bool },
}

fn header_button(
    id: &'static str,
    icon: IconName,
    title: SharedString,
    action: Box<dyn Action>,
    target: &ActionTarget,
) -> IconButton {
    IconButton::new(id, icon)
        .shape(IconButtonShape::Square)
        .size(ButtonSize::Default)
        .icon_size(IconSize::Small)
        .icon_color(Color::Muted)
        .tooltip(target.tooltip(title, action.boxed_clone()))
        .on_click(target.on_click(action))
}

pub fn search_header(
    mode: HeaderMode,
    filters_open: bool,
    target: &ActionTarget,
) -> SidebarPanelHeader {
    let mut header = SidebarPanelHeader::new().title(ui_text::text!("Search"));
    match mode {
        HeaderMode::EmptyQuery => {}
        HeaderMode::Searching => {
            header = header.end_slot(header_button(
                "search-panel-stop",
                IconName::Close,
                ui_text::text!("Stop"),
                Box::new(crate::search_panel::StopSearch),
                target,
            ));
        }
        HeaderMode::Results { all_collapsed } => {
            let (title, action): (SharedString, Box<dyn Action>) = if all_collapsed {
                (
                    ui_text::text!("Expand All"),
                    Box::new(crate::search_panel::ExpandAllEntries),
                )
            } else {
                (
                    ui_text::text!("Collapse All"),
                    Box::new(crate::search_panel::CollapseAllEntries),
                )
            };
            header = header
                .end_slot(header_button(
                    "search-panel-refresh",
                    IconName::RotateCw,
                    ui_text::text!("Refresh"),
                    Box::new(crate::search_panel::RefreshResults),
                    target,
                ))
                .end_slot(header_button(
                    "search-panel-collapse",
                    IconName::ChevronUpDown,
                    title,
                    action,
                    target,
                ));
        }
    }
    header.end_slot(
        header_button(
            "search-panel-filters",
            IconName::Ellipsis,
            ui_text::text!("Toggle Search Details"),
            Box::new(crate::project_search::ToggleFilters),
            target,
        )
        .toggle_state(filters_open),
    )
}

/// The removable folder chip above the query, set by "Find in folder…".
pub fn scope_chip(directory: SharedString, target: &ActionTarget, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    h_flex().px(px(12.0)).pb(px(6.0)).child(
        h_flex()
            .id("search-panel-scope")
            .h(px(20.0))
            .pl(px(7.0))
            .pr(px(3.0))
            .gap(px(4.0))
            .rounded_full()
            .border_1()
            .border_color(moon.accent_human)
            .bg(moon.accent_human_subtle)
            .text_size(px(11.0))
            .text_color(colors.text)
            .child(
                Icon::new(IconName::Folder)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(directory)
            .child(
                IconButton::new("search-panel-clear-scope", IconName::Close)
                    .shape(IconButtonShape::Square)
                    .icon_size(IconSize::XSmall)
                    .tooltip(target.tooltip(
                        ui_text::text!("Search the Whole Project"),
                        Box::new(crate::search_panel::ClearScope),
                    ))
                    .on_click(target.on_click(Box::new(crate::search_panel::ClearScope))),
            ),
    )
}

fn option_toggle(
    id: &'static str,
    label: &'static str,
    title: SharedString,
    enabled: bool,
    action: Box<dyn Action>,
    target: &ActionTarget,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    div()
        .id(id)
        .flex_none()
        .min_w(px(20.0))
        .h(px(20.0))
        .px(px(3.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .font_family(ThemeSettings::get_global(cx).buffer_font.family.clone())
        .font_weight(FontWeight::MEDIUM)
        .text_size(px(11.0))
        .cursor_pointer()
        .map(|this| {
            if enabled {
                this.bg(moon.accent_human_subtle)
                    .border_1()
                    .border_color(moon.accent_human)
                    .text_color(moon.accent_human_text)
            } else {
                this.text_color(colors.text_muted)
                    .hover(|style| style.bg(colors.ghost_element_hover))
            }
        })
        .tooltip(target.tooltip(title, action.boxed_clone()))
        .on_click(target.on_click(action))
        .child(label)
}

/// The query field's state: focus ring, error border and the phase loader while searching.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QueryFieldState {
    pub focused: bool,
    pub error: bool,
    /// `Some` while searching; the inner value pins the loader frame for previews.
    pub loading: Option<Option<f32>>,
}

fn field_frame(height: Pixels, focused: bool, error: bool, cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let border = if error {
        cx.theme().status().error
    } else if focused {
        colors.border_focused
    } else {
        colors.border_variant
    };
    h_flex()
        .flex_1()
        .min_w_0()
        .h(height)
        .pl(px(8.0))
        .pr(px(6.0))
        .gap(px(6.0))
        .rounded(px(6.0))
        .bg(moon.surface_sunken)
        .border_1()
        .border_color(border)
        .when(focused && !error, |this| {
            this.shadow(vec![gpui::BoxShadow {
                color: moon.focus_glow,
                offset: gpui::point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(3.0),
                inset: false,
            }])
        })
        .text_size(px(13.0))
}

fn chevron_column(
    replace_open: bool,
    filter_count: usize,
    target: &ActionTarget,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    div()
        .id("search-panel-toggle-replace")
        .relative()
        .flex_none()
        .w(px(16.0))
        .h(QUERY_FIELD_HEIGHT)
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(colors.ghost_element_hover))
        .tooltip(target.tooltip(ui_text::text!("Toggle Replace"), Box::new(ToggleReplace)))
        .on_click(target.on_click(Box::new(ToggleReplace)))
        .child(
            Icon::new(if replace_open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(IconSize::XSmall)
            .color(Color::Muted),
        )
        .when(filter_count > 0, |this| {
            this.child(
                div()
                    .absolute()
                    .bottom(px(1.0))
                    .right(px(-2.0))
                    .min_w(px(11.0))
                    .h(px(11.0))
                    .px(px(2.0))
                    .rounded_full()
                    .bg(colors.element_background)
                    .text_size(px(8.0))
                    .line_height(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text_muted)
                    .flex()
                    .justify_center()
                    .child(filter_count.to_string()),
            )
        })
}

/// The query row: chevron (Replace), then the 28px field with Aa / ab / .* on the right.
/// `filter_count` shows on the chevron while the filters are closed.
pub fn query_row(
    input: AnyElement,
    state: QueryFieldState,
    options: SearchOptions,
    replace_open: bool,
    filter_count: usize,
    target: &ActionTarget,
    cx: &App,
) -> impl IntoElement {
    let loader = state.loading.map(|phase| {
        let loader = PhaseLoader::new("search-panel-query-phase")
            .size(px(12.0))
            .variant(PhaseLoaderVariant::Human);
        match phase {
            Some(phase) => loader.phase_override(phase),
            None => loader,
        }
    });
    h_flex()
        .pl(px(4.0))
        .pr(px(8.0))
        .pb(px(6.0))
        .gap(px(4.0))
        .child(chevron_column(replace_open, filter_count, target, cx))
        .child(
            field_frame(QUERY_FIELD_HEIGHT, state.focused, state.error, cx)
                .child(
                    Icon::new(IconName::MagnifyingGlass)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(div().flex_1().min_w_0().child(input))
                .child(
                    h_flex()
                        .flex_none()
                        .gap(px(2.0))
                        .children(loader)
                        .child(option_toggle(
                            "search-panel-case",
                            "Aa",
                            ui_text::text!("Match Case"),
                            options.contains(SearchOptions::CASE_SENSITIVE),
                            Box::new(ToggleCaseSensitive),
                            target,
                            cx,
                        ))
                        .child(option_toggle(
                            "search-panel-word",
                            "ab",
                            ui_text::text!("Match Whole Word"),
                            options.contains(SearchOptions::WHOLE_WORD),
                            Box::new(ToggleWholeWord),
                            target,
                            cx,
                        ))
                        .child(option_toggle(
                            "search-panel-regex",
                            ".*",
                            ui_text::text!("Use Regular Expression"),
                            options.contains(SearchOptions::REGEX),
                            Box::new(ToggleRegex),
                            target,
                            cx,
                        )),
                ),
        )
}

/// The Replace row under the query, opened by the chevron or ⌘⇧H.
pub fn replace_row(
    input: AnyElement,
    focused: bool,
    can_replace: bool,
    target: &ActionTarget,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .pl(px(4.0))
        .pr(px(8.0))
        .pb(px(6.0))
        .gap(px(4.0))
        .child(div().flex_none().w(px(16.0)))
        .child(
            field_frame(QUERY_FIELD_HEIGHT, focused, false, cx)
                .child(
                    Icon::new(IconName::Replace)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(div().flex_1().min_w_0().child(input))
                .child(
                    IconButton::new("search-panel-replace-all-inline", IconName::Check)
                        .shape(IconButtonShape::Square)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .disabled(!can_replace)
                        .tooltip(
                            target.tooltip(ui_text::text!("Replace All"), Box::new(ReplaceAll)),
                        )
                        .on_click(target.on_click(Box::new(ReplaceAll))),
                ),
        )
}

/// The filter chips: "Use .gitignore" and "Include ignored" read the same switch from both sides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FilterChips {
    pub include_ignored: bool,
    pub open_files_only: bool,
}

fn filter_chip(
    id: &'static str,
    label: SharedString,
    selected: bool,
    action: Box<dyn Action>,
    target: &ActionTarget,
) -> ui::ToggleChip {
    ui::ToggleChip::new(id, label)
        .selected(selected)
        .on_click(target.on_click(action))
}

pub fn filters_block(
    include_input: AnyElement,
    include_focused: bool,
    exclude_input: AnyElement,
    exclude_focused: bool,
    chips: FilterChips,
    target: &ActionTarget,
    cx: &App,
) -> impl IntoElement {
    let label = |text: SharedString| {
        div()
            .text_size(px(11.0))
            .text_color(cx.theme().colors().text_muted)
            .child(text)
    };
    v_flex()
        .pl(px(24.0))
        .pr(px(12.0))
        .pb(px(8.0))
        .gap(px(4.0))
        .child(label(ui_text::text!("files to include")))
        .child(h_flex().child(
            field_frame(FILTER_FIELD_HEIGHT, include_focused, false, cx).child(include_input),
        ))
        .child(label(ui_text::text!("files to exclude")))
        .child(h_flex().child(
            field_frame(FILTER_FIELD_HEIGHT, exclude_focused, false, cx).child(exclude_input),
        ))
        .child(
            h_flex()
                .mt(px(2.0))
                .gap(px(6.0))
                .flex_wrap()
                .child(filter_chip(
                    "search-panel-use-gitignore",
                    ui_text::text!("Use .gitignore"),
                    !chips.include_ignored,
                    Box::new(ToggleIncludeIgnored),
                    target,
                ))
                .child(filter_chip(
                    "search-panel-open-files-only",
                    ui_text::text!("Open files only"),
                    chips.open_files_only,
                    Box::new(crate::search_panel::ToggleOpenFilesOnly),
                    target,
                ))
                .child(filter_chip(
                    "search-panel-include-ignored",
                    ui_text::text!("Include ignored"),
                    chips.include_ignored,
                    Box::new(ToggleIncludeIgnored),
                    target,
                )),
        )
}

/// The error under the query field ("Unclosed group at position 4: back(off").
pub fn query_error(message: SharedString, cx: &App) -> impl IntoElement {
    let status = cx.theme().status();
    div().px(px(12.0)).pb(px(6.0)).child(
        div()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(status.error_background.opacity(0.35))
            .text_size(px(11.0))
            .line_height(px(15.0))
            .text_color(status.error)
            .child(message),
    )
}

fn banner(notice: InlineNotice) -> impl IntoElement {
    div().px(px(8.0)).pt(px(4.0)).pb(px(8.0)).child(notice)
}

pub fn index_banner(percent: Option<u8>) -> impl IntoElement {
    banner(InlineNotice::new(
        NoticeKind::Info,
        SharedString::from(index_banner_text(percent)),
    ))
}

pub fn too_many_banner(target: &ActionTarget) -> impl IntoElement {
    banner(
        InlineNotice::new(
            NoticeKind::Warning,
            ui_text::text!("Showing the first 10,000 results. Narrow the search with filters."),
        )
        .action(
            LinkText::new("search-panel-add-filters", ui_text::text!("Add filters"))
                .on_click(target.on_click(Box::new(crate::search_panel::OpenFilters))),
        ),
    )
}

pub fn unreadable_banner(count: usize, on_show_files: Option<ClickHandler>) -> impl IntoElement {
    let show_files = LinkText::new("search-panel-show-unreadable", ui_text::text!("Show files"));
    let show_files = match on_show_files {
        Some(handler) => show_files.on_click(move |event, window, cx| handler(event, window, cx)),
        None => show_files,
    };
    banner(
        InlineNotice::new(
            NoticeKind::Warning,
            SharedString::from(unreadable_banner_text(count)),
        )
        .action(show_files),
    )
}

/// "24 results in 6 files" · Open in editor · ⊚ Ask agent.
pub fn meta_line(
    summary: SharedString,
    show_links: bool,
    target: &ActionTarget,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    h_flex()
        .h(META_LINE_HEIGHT)
        .flex_none()
        .px(px(12.0))
        .gap(px(10.0))
        .text_size(px(11.0))
        .text_color(colors.text_muted)
        .child(div().flex_1().min_w_0().truncate().child(summary))
        .when(show_links, |this| {
            this.child(
                LinkText::new(
                    "search-panel-open-in-editor",
                    ui_text::text!("Open in editor"),
                )
                .on_click(target.on_click(Box::new(crate::search_panel::OpenInEditor))),
            )
            .child(
                LinkText::new("search-panel-ask-agent", ui_text::text!("⊚ Ask agent"))
                    .color(cx.theme().moon().accent_agent_text)
                    .on_click(target.on_click(ask_agent_action())),
            )
        })
}

/// Everything a file row shows.
#[derive(Clone, Debug, PartialEq)]
pub struct FileRowView {
    pub file_name: SharedString,
    pub directory: SharedString,
    pub icon: Option<SharedString>,
    pub match_count: usize,
    pub expanded: bool,
}

fn selection_marker(cx: &App) -> impl IntoElement {
    div()
        .absolute()
        .left_0()
        .top(px(3.0))
        .bottom(px(3.0))
        .w(px(2.0))
        .rounded(px(2.0))
        .bg(cx.theme().moon().accent_human)
}

fn row_background(selected: bool, focused: bool, cx: &App) -> Option<Hsla> {
    let colors = cx.theme().colors();
    match (selected, focused) {
        (true, true) => Some(colors.ghost_element_selected),
        (true, false) => Some(cx.theme().moon().ghost_selected_inactive),
        _ => None,
    }
}

/// A 24px file row: chevron, icon, name, dim path, count.
pub fn file_row(
    id: impl Into<ElementId>,
    file: &FileRowView,
    selected: bool,
    focused: bool,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let colors = cx.theme().colors();
    let icon = match &file.icon {
        Some(path) => Icon::from_path(path.clone()),
        None => Icon::new(IconName::File),
    };
    h_flex()
        .id(id)
        .relative()
        .h(FILE_ROW_HEIGHT)
        .flex_none()
        .pl(px(6.0))
        .pr(px(8.0))
        .gap(px(5.0))
        .text_size(px(13.0))
        .text_color(colors.text)
        .cursor_pointer()
        .when_some(row_background(selected, focused, cx), |this, background| {
            this.bg(background)
        })
        .when(!selected, |this| {
            this.hover(|style| style.bg(colors.ghost_element_hover))
        })
        .when(selected && focused, |this| this.child(selection_marker(cx)))
        .child(
            Icon::new(if file.expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(IconSize::XSmall)
            .color(Color::Muted),
        )
        .child(icon.size(IconSize::Small).color(Color::Muted))
        .child(div().flex_none().child(file.file_name.clone()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.0))
                .text_color(colors.text_muted)
                .child(file.directory.clone()),
        )
        .child(
            div()
                .flex_none()
                .min_w(px(16.0))
                .h(px(16.0))
                .px(px(5.0))
                .rounded(px(8.0))
                .bg(colors.element_background)
                .text_size(px(10.0))
                .line_height(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_muted)
                .flex()
                .justify_center()
                .child(format_count(file.match_count)),
        )
}

/// Everything a match line shows. `match_range` indexes `text`.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchRowView {
    pub line_number: u32,
    pub text: String,
    pub match_range: Range<usize>,
    /// The text the match becomes, shown inline after the struck original.
    pub replacement: Option<String>,
}

/// The line with the match bold on the editor-match background, or the struck original
/// followed by the replacement.
pub fn match_line_text(
    row: &MatchRowView,
    cx: &App,
) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    let colors = cx.theme().colors();
    let start = row.match_range.start.min(row.text.len());
    let end = row.match_range.end.clamp(start, row.text.len());
    match &row.replacement {
        Some(replacement) => {
            let (before, rest) = row.text.split_at(start);
            let (matched, after) = rest.split_at(end - start);
            let removed = before.len()..before.len() + matched.len();
            let added = removed.end..removed.end + replacement.len();
            (
                format!("{before}{matched}{replacement}{after}"),
                vec![
                    (
                        removed,
                        HighlightStyle {
                            color: Some(colors.version_control_deleted),
                            background_color: Some(colors.version_control_deleted.opacity(0.16)),
                            strikethrough: Some(StrikethroughStyle {
                                thickness: px(1.0),
                                color: Some(colors.version_control_deleted),
                            }),
                            ..HighlightStyle::default()
                        },
                    ),
                    (
                        added,
                        HighlightStyle {
                            color: Some(colors.version_control_added),
                            background_color: Some(colors.version_control_added.opacity(0.16)),
                            ..HighlightStyle::default()
                        },
                    ),
                ],
            )
        }
        None => (
            row.text.clone(),
            vec![(
                start..end,
                HighlightStyle {
                    color: Some(colors.text),
                    background_color: Some(colors.search_match_background),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..HighlightStyle::default()
                },
            )],
        ),
    }
}

/// Hover actions on a match line: ⇄ replace this one, ✕ dismiss.
pub struct MatchRowActions {
    pub on_replace: Option<ClickHandler>,
    pub on_dismiss: Option<ClickHandler>,
    /// Shows the actions without a hover (previews).
    pub always_visible: bool,
}

/// A 22px match line: line number, mono 12 text, hover actions.
pub fn match_row(
    id: impl Into<ElementId>,
    row: &MatchRowView,
    selected: bool,
    focused: bool,
    hovered: bool,
    actions: MatchRowActions,
    window: &Window,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let colors = cx.theme().colors();
    let id = id.into();
    let group = SharedString::from(format!("search-panel-match-group-{id}"));
    let buffer_font = ThemeSettings::get_global(cx).buffer_font.family.clone();
    let mut text_style = window.text_style();
    text_style.font_family = buffer_font.clone();
    text_style.font_size = px(12.0).into();
    text_style.color = colors.text_muted;
    let (text, highlights) = match_line_text(row, cx);
    let label = StyledText::new(text).with_default_highlights(&text_style, highlights);
    let action_button = |suffix: &'static str,
                         icon: IconName,
                         title: SharedString,
                         handler: Option<ClickHandler>| {
        IconButton::new(SharedString::from(format!("{id}-{suffix}")), icon)
            .shape(IconButtonShape::Square)
            .icon_size(IconSize::XSmall)
            .icon_color(Color::Muted)
            .tooltip(Tooltip::text(title))
            .when_some(handler, |this, handler| {
                this.on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    handler(event, window, cx)
                })
            })
    };
    let buttons = h_flex()
        .flex_none()
        .gap(px(2.0))
        .child(action_button(
            "replace",
            IconName::Replace,
            ui_text::text!("Replace This Match"),
            actions.on_replace,
        ))
        .child(action_button(
            "dismiss",
            IconName::Close,
            ui_text::text!("Dismiss"),
            actions.on_dismiss,
        ));
    let buttons = if actions.always_visible {
        buttons
    } else {
        buttons.visible_on_hover(group.clone())
    };
    h_flex()
        .id(id)
        .group(group)
        .relative()
        .h(MATCH_ROW_HEIGHT)
        .flex_none()
        .pl(px(34.0))
        .pr(px(8.0))
        .gap(px(8.0))
        .cursor_pointer()
        .when_some(row_background(selected, focused, cx), |this, background| {
            this.bg(background)
        })
        .when(hovered && !selected, |this| {
            this.bg(colors.ghost_element_hover)
        })
        .when(!selected, |this| {
            this.hover(|style| style.bg(colors.ghost_element_hover))
        })
        .when(selected && focused, |this| this.child(selection_marker(cx)))
        .child(
            div()
                .flex_none()
                .w(px(20.0))
                .text_right()
                .font_family(buffer_font)
                .text_size(px(12.0))
                .text_color(colors.editor_line_number)
                .child(row.line_number.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
        .child(buttons)
}

/// A query from search history, shown under the empty state.
#[derive(Clone, Debug, PartialEq)]
pub struct RecentQuery {
    pub query: SharedString,
    pub hint: Option<SharedString>,
}

pub fn empty_query_state(
    total_files: usize,
    recent: &[RecentQuery],
    on_select: Option<Rc<dyn Fn(SharedString, &mut Window, &mut App)>>,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let buffer_font = ThemeSettings::get_global(cx).buffer_font.family.clone();
    v_flex()
        .w_full()
        .child(
            div().pt(px(28.0)).pb(px(12.0)).child(
                EmptyState::new(ui_text::text!(
                    id = "empty.search.empty_query.title",
                    "A clear sky."
                ))
                .compact()
                .subtitle(SharedString::from(empty_query_subtitle(total_files))),
            ),
        )
        .when(!recent.is_empty(), |this| {
            this.child(
                v_flex()
                    .px(px(6.0))
                    .child(
                        div()
                            .px(px(8.0))
                            .pt(px(6.0))
                            .pb(px(2.0))
                            .child(overline_label(ui_text::text!("Recent"), colors.text_muted)),
                    )
                    .children(recent.iter().enumerate().map(|(index, recent)| {
                        let query = recent.query.clone();
                        let on_select = on_select.clone();
                        h_flex()
                            .id(("search-panel-recent", index))
                            .h(px(26.0))
                            .px(px(8.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .hover(|style| style.bg(colors.ghost_element_hover))
                            .font_family(buffer_font.clone())
                            .text_size(px(12.0))
                            .text_color(colors.text)
                            .child(div().flex_1().min_w_0().truncate().child(query.clone()))
                            .when_some(recent.hint.clone(), |this, hint| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.0))
                                        .text_color(colors.text_muted)
                                        .child(hint),
                                )
                            })
                            .when_some(on_select, |this, on_select| {
                                this.on_click(move |_, window, cx| {
                                    on_select(query.clone(), window, cx)
                                })
                            })
                    })),
            )
        })
}

pub fn no_results_state(
    query: &str,
    total_files: usize,
    include_ignored: bool,
    target: &ActionTarget,
) -> impl IntoElement {
    div().pt(px(28.0)).px(px(18.0)).child(
        EmptyState::new(ui_text::text!(
            id = "empty.search.no_results.title",
            "Nothing in this part of the sky."
        ))
        .compact()
        .subtitle(SharedString::from(no_results_message(query, total_files)))
        .action(
            v_flex()
                .items_center()
                .gap(px(6.0))
                .when(!include_ignored, |this| {
                    this.child(
                        Button::new(
                            "search-panel-include-ignored-files",
                            ui_text::text!("Include ignored files"),
                        )
                        .style(ButtonStyle::Secondary)
                        .size(ButtonSize::Compact)
                        .on_click(target.on_click(Box::new(ToggleIncludeIgnored))),
                    )
                })
                .child(
                    Button::new(
                        "search-panel-ask-agent-to-find",
                        ui_text::text!("Ask an agent to find it"),
                    )
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::Compact)
                    .on_click(target.on_click(ask_agent_action())),
                ),
        ),
    )
}

/// A small button with a keycap after its label ("Replace all ⌘⇧1").
fn kbd_button(
    id: &'static str,
    label: SharedString,
    style: ButtonStyle,
    keys: &'static str,
    disabled: bool,
    cx: &App,
) -> ButtonLike {
    let label_color = match style {
        ButtonStyle::PrimaryHuman if !disabled => Color::Custom(cx.theme().moon().text_on_accent),
        _ if disabled => Color::Disabled,
        _ => Color::Default,
    };
    ButtonLike::new(id)
        .disabled(disabled)
        .style(style)
        .size(ButtonSize::Compact)
        .child(
            h_flex()
                .gap(px(6.0))
                .px(px(4.0))
                .child(Label::new(label).size(LabelSize::Small).color(label_color))
                .child(Kbd::new(keys)),
        )
}

/// Replace all ⌘⇧1 and the ghost "Ask agent to refactor" after the replace preview.
pub fn replace_actions(can_replace: bool, target: &ActionTarget, cx: &App) -> impl IntoElement {
    h_flex()
        .px(px(12.0))
        .py(px(10.0))
        .gap(px(6.0))
        .child(
            kbd_button(
                "search-panel-replace-all",
                ui_text::text!("Replace all"),
                ButtonStyle::PrimaryHuman,
                "⌘⇧1",
                !can_replace,
                cx,
            )
            .on_click(target.on_click(Box::new(ReplaceAll))),
        )
        .child(
            Button::new(
                "search-panel-ask-agent-to-refactor",
                ui_text::text!("Ask agent to refactor"),
            )
            .style(ButtonStyle::Subtle)
            .size(ButtonSize::Compact)
            .on_click(target.on_click(ask_agent_action())),
        )
}

/// "Replace 312 matches in 64 files?" over the panel, Cancel esc / Replace all ↵.
pub fn replace_confirm_dialog(
    match_count: usize,
    file_count: usize,
    target: &ActionTarget,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    div()
        .id("search-panel-replace-confirm")
        .absolute()
        .left(px(14.0))
        .right(px(14.0))
        .top(px(150.0))
        .p(px(16.0))
        .rounded(px(14.0))
        .bg(moon.surface_elevated)
        .border_1()
        .border_color(moon.rim_light_start)
        .shadow_lg()
        .occlude()
        .child(
            div()
                .mb(px(6.0))
                .text_size(px(14.0))
                .line_height(px(20.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .child(replace_confirm_title(match_count, file_count)),
        )
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(colors.text_muted)
                .child(ui_text::text!(
                    "Files that are open will be changed too. You can undo this with ⌘Z from the Search panel."
                )),
        )
        .child(
            h_flex()
                .mt(px(14.0))
                .gap(px(8.0))
                .justify_end()
                .child(
                    kbd_button("search-panel-replace-cancel", ui_text::text!("Cancel"), ButtonStyle::Subtle, "esc", false, cx).on_click(target.on_click(Box::new(menu::Cancel))),
                )
                .child(
                    kbd_button("search-panel-replace-confirm-all", ui_text::text!("Replace all"), ButtonStyle::PrimaryHuman, "↵", false, cx).on_click(target.on_click(Box::new(menu::Confirm))),
                ),
        )
}

pub fn searching_footer(
    searched_files: Option<usize>,
    total_files: usize,
    target: &ActionTarget,
) -> SidebarFooter {
    SidebarFooter::new(SharedString::from(searching_footer_text(
        searched_files,
        total_files,
    )))
    .end(
        LinkText::new("search-panel-footer-stop", ui_text::text!("Stop"))
            .on_click(target.on_click(Box::new(crate::search_panel::StopSearch))),
    )
}

pub fn results_footer() -> SidebarFooter {
    SidebarFooter::new(ui_text::text!("F4 next · ⇧F4 previous"))
}

/// The panel surface; the live panel fills its dock, previews are a 320×430 card cell.
pub fn panel_surface(cx: &App) -> gpui::Div {
    v_flex()
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(cx.theme().moon().surface_panel)
        .text_ui(cx)
}

/// The match-count side of a fake result tree in a preview.
struct PreviewFile {
    file: FileRowView,
    matches: Vec<MatchRowView>,
}

fn preview_match(line_number: u32, before: &str, matched: &str, after: &str) -> MatchRowView {
    MatchRowView {
        line_number,
        text: format!("{before}{matched}{after}"),
        match_range: before.len()..before.len() + matched.len(),
        replacement: None,
    }
}

fn preview_file(
    name: &'static str,
    directory: &'static str,
    count: usize,
    expanded: bool,
) -> FileRowView {
    FileRowView {
        file_name: SharedString::new_static(name),
        directory: SharedString::new_static(directory),
        icon: None,
        match_count: count,
        expanded,
    }
}

fn backoff_results() -> Vec<PreviewFile> {
    vec![
        PreviewFile {
            file: preview_file("client.rs", "src/http", 4, true),
            matches: vec![
                preview_match(42, "let delay = ", "backoff", "(attempt);"),
                preview_match(57, "fn ", "backoff", "(n: u32) -> Duration {"),
                preview_match(61, "// exponential ", "backoff", " with jitter"),
                preview_match(88, ".with(", "backoff", "::default())"),
            ],
        },
        PreviewFile {
            file: preview_file("retry.rs", "src/agent", 2, true),
            matches: vec![
                preview_match(12, "use crate::http::", "backoff", ";"),
                preview_match(30, "", "backoff", "(self.tries)"),
            ],
        },
        PreviewFile {
            file: preview_file("policy.rs", "src/http", 1, false),
            matches: Vec::new(),
        },
        PreviewFile {
            file: preview_file("README.md", "", 3, false),
            matches: Vec::new(),
        },
    ]
}

/// Renders a fixed result tree; `limit` caps rows per file, `hovered` forces the hover look on
/// one match line.
fn preview_tree(
    files: Vec<PreviewFile>,
    limit: Option<usize>,
    selected: Option<(usize, usize)>,
    hovered: Option<(usize, usize)>,
    replacement: Option<&str>,
    window: &Window,
    cx: &App,
) -> Vec<AnyElement> {
    let mut rows = Vec::new();
    for (file_index, preview) in files.into_iter().enumerate() {
        rows.push(
            file_row(
                ("preview-file", file_index),
                &preview.file,
                false,
                false,
                cx,
            )
            .into_any_element(),
        );
        if !preview.file.expanded {
            continue;
        }
        let count = limit.unwrap_or(preview.matches.len());
        for (match_index, mut row) in preview.matches.into_iter().take(count).enumerate() {
            row.replacement = replacement.map(str::to_string);
            let is_hovered = hovered == Some((file_index, match_index));
            rows.push(
                match_row(
                    SharedString::from(format!("preview-match-{file_index}-{match_index}")),
                    &row,
                    selected == Some((file_index, match_index)),
                    true,
                    is_hovered,
                    MatchRowActions {
                        on_replace: None,
                        on_dismiss: None,
                        always_visible: is_hovered,
                    },
                    window,
                    cx,
                )
                .into_any_element(),
            );
        }
    }
    rows
}

/// A query field's text in a preview: the value and the caret.
fn preview_input(text: &'static str, caret: bool, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    if text.is_empty() {
        return div()
            .text_color(colors.text_placeholder)
            .child(ui_text::text!("Search"))
            .into_any_element();
    }
    h_flex()
        .text_color(colors.text)
        .child(text)
        .when(caret, |this| {
            this.child(
                div()
                    .ml(px(1.0))
                    .w(px(1.0))
                    .h(px(14.0))
                    .bg(cx.theme().players().local().cursor),
            )
        })
        .into_any_element()
}

fn preview_query(
    text: &'static str,
    state: QueryFieldState,
    options: SearchOptions,
    replace_open: bool,
    cx: &App,
) -> AnyElement {
    query_row(
        preview_input(text, true, cx),
        state,
        options,
        replace_open,
        0,
        &ActionTarget::preview(),
        cx,
    )
    .into_any_element()
}

fn preview_replace(cx: &App) -> AnyElement {
    replace_row(
        preview_input("retry_delay", false, cx),
        false,
        true,
        &ActionTarget::preview(),
        cx,
    )
    .into_any_element()
}

/// The 12 cells of the `SearchPanel` design card: (id, width, height).
pub const SEARCH_PANEL_CELLS: &[(&str, f32, f32)] = &[
    ("empty", 320.0, CELL_HEIGHT),
    ("searching", 320.0, CELL_HEIGHT),
    ("results", 320.0, CELL_HEIGHT),
    ("replace", 320.0, CELL_HEIGHT),
    ("filters", 320.0, CELL_HEIGHT),
    ("no-results", 320.0, CELL_HEIGHT),
    ("invalid-regex", 320.0, CELL_HEIGHT),
    ("indexing", 320.0, CELL_HEIGHT),
    ("too-many", 320.0, CELL_HEIGHT),
    ("replace-confirm", 320.0, CELL_HEIGHT),
    ("unreadable", 320.0, CELL_HEIGHT),
    ("scoped", 320.0, CELL_HEIGHT),
];

const PREVIEW_TOTAL_FILES: usize = 12_480;
const PREVIEW_PHASE: f32 = 0.25;

/// One cell of the `SearchPanel` card, drawn with the live panel's elements and fixed data.
pub fn search_panel_cell(id: &str, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let target = ActionTarget::preview();
    let none = SearchOptions::NONE;
    let results_header = HeaderMode::Results {
        all_collapsed: false,
    };
    let focused = QueryFieldState {
        focused: true,
        ..QueryFieldState::default()
    };
    let resting = QueryFieldState::default();
    let loading = QueryFieldState {
        loading: Some(Some(PREVIEW_PHASE)),
        ..QueryFieldState::default()
    };
    let cx = &*cx;
    let mut sections: Vec<AnyElement> = Vec::new();
    let mut footer: Option<AnyElement> = None;
    let mut overlay: Option<AnyElement> = None;
    let summary = |text: String| SharedString::from(text);
    match id {
        "empty" => {
            sections.push(search_header(HeaderMode::EmptyQuery, false, &target).into_any_element());
            sections.push(preview_query("", focused, none, false, cx));
            sections.push(
                empty_query_state(
                    PREVIEW_TOTAL_FILES,
                    &[
                        RecentQuery {
                            query: "backoff".into(),
                            hint: Some("src/**".into()),
                        },
                        RecentQuery {
                            query: "TODO\\(han\\)".into(),
                            hint: Some(".*".into()),
                        },
                        RecentQuery {
                            query: "RetryPolicy".into(),
                            hint: None,
                        },
                    ],
                    None,
                    cx,
                )
                .into_any_element(),
            );
        }
        "searching" => {
            sections.push(search_header(HeaderMode::Searching, false, &target).into_any_element());
            sections.push(preview_query(
                "backoff",
                QueryFieldState {
                    focused: true,
                    loading: Some(Some(PREVIEW_PHASE)),
                    error: false,
                },
                none,
                false,
                cx,
            ));
            sections.push(
                meta_line(
                    summary(results_summary(
                        9,
                        2,
                        SearchProgress::Streaming,
                        false,
                        false,
                    )),
                    false,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            let mut files = backoff_results();
            files.truncate(2);
            sections.extend(preview_tree(files, Some(4), None, None, None, window, cx));
            sections.push(ui::SkeletonRows::new(3).into_any_element());
            footer = Some(
                searching_footer(Some(7_210), PREVIEW_TOTAL_FILES, &target).into_any_element(),
            );
        }
        "results" => {
            sections.push(search_header(results_header, false, &target).into_any_element());
            sections.push(preview_query("backoff", resting, none, false, cx));
            sections.push(
                meta_line(
                    summary(results_summary(24, 6, SearchProgress::Idle, false, false)),
                    true,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            sections.extend(preview_tree(
                backoff_results(),
                None,
                Some((0, 0)),
                Some((0, 1)),
                None,
                window,
                cx,
            ));
            footer = Some(results_footer().into_any_element());
        }
        "replace" => {
            sections.push(search_header(results_header, false, &target).into_any_element());
            sections.push(preview_query("backoff", resting, none, true, cx));
            sections.push(preview_replace(cx));
            sections.push(
                meta_line(
                    summary(results_summary(24, 6, SearchProgress::Idle, false, true)),
                    true,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            let mut files = backoff_results();
            files.truncate(2);
            if let Some(first) = files.first_mut() {
                first.matches.truncate(2);
            }
            if let Some(second) = files.get_mut(1) {
                second.matches.truncate(1);
            }
            sections.extend(preview_tree(
                files,
                None,
                None,
                Some((0, 1)),
                Some("retry_delay"),
                window,
                cx,
            ));
            sections.push(replace_actions(true, &target, cx).into_any_element());
        }
        "filters" => {
            sections.push(search_header(results_header, true, &target).into_any_element());
            sections.push(preview_query("backoff", resting, none, false, cx));
            sections.push(
                filters_block(
                    preview_input("src/**", false, cx),
                    false,
                    preview_input("target/, *.lock", false, cx),
                    false,
                    FilterChips::default(),
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            sections.push(
                meta_line(
                    summary(results_summary(8, 2, SearchProgress::Idle, false, false)),
                    true,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            let mut files = backoff_results();
            files.truncate(1);
            sections.extend(preview_tree(files, Some(2), None, None, None, window, cx));
        }
        "no-results" => {
            sections.push(search_header(results_header, false, &target).into_any_element());
            sections.push(preview_query("retyr", focused, none, false, cx));
            sections.push(
                no_results_state("retyr", PREVIEW_TOTAL_FILES, false, &target).into_any_element(),
            );
        }
        "invalid-regex" => {
            sections.push(search_header(results_header, false, &target).into_any_element());
            sections.push(preview_query(
                "back(off",
                QueryFieldState {
                    error: true,
                    ..QueryFieldState::default()
                },
                SearchOptions::REGEX,
                false,
                cx,
            ));
            sections.push(
                query_error(
                    summary(describe_regex_error(
                        "back(off",
                        "Parsing error at position 4: Opening parenthesis without closing parenthesis",
                    )),
                    cx,
                )
                .into_any_element(),
            );
            let mut files = backoff_results();
            files.truncate(1);
            let mut dimmed = vec![
                meta_line(
                    summary(results_summary(24, 6, SearchProgress::Idle, false, false)),
                    false,
                    &target,
                    cx,
                )
                .into_any_element(),
            ];
            dimmed.extend(preview_tree(files, Some(1), None, None, None, window, cx));
            sections.push(v_flex().opacity(0.4).children(dimmed).into_any_element());
        }
        "indexing" => {
            sections.push(search_header(results_header, false, &target).into_any_element());
            sections.push(preview_query("backoff", loading, none, false, cx));
            sections.push(index_banner(Some(64)).into_any_element());
            sections.push(
                meta_line(
                    summary(results_summary(
                        6,
                        2,
                        SearchProgress::WaitingForScan,
                        false,
                        false,
                    )),
                    true,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            let mut files = backoff_results();
            files.truncate(1);
            sections.extend(preview_tree(files, Some(1), None, None, None, window, cx));
        }
        "too-many" => {
            sections.push(search_header(results_header, false, &target).into_any_element());
            sections.push(preview_query("let", resting, none, false, cx));
            sections.push(too_many_banner(&target).into_any_element());
            sections.push(
                meta_line(
                    summary(results_summary(
                        SEARCH_RESULT_CAP,
                        812,
                        SearchProgress::Idle,
                        true,
                        false,
                    )),
                    true,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            sections.extend(preview_tree(
                vec![PreviewFile {
                    file: preview_file("client.rs", "src/http", 214, true),
                    matches: vec![
                        preview_match(3, "", "let", " client = Client::new();"),
                        preview_match(9, "", "let", " req = build(url);"),
                    ],
                }],
                None,
                None,
                None,
                None,
                window,
                cx,
            ));
        }
        "replace-confirm" => {
            sections.push(search_header(results_header, false, &target).into_any_element());
            sections.push(preview_query("backoff", resting, none, true, cx));
            sections.push(preview_replace(cx));
            sections.push(
                meta_line(
                    summary(results_summary(312, 64, SearchProgress::Idle, false, true)),
                    false,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            overlay = Some(replace_confirm_dialog(312, 64, &target, cx).into_any_element());
        }
        "unreadable" => {
            sections.push(search_header(results_header, false, &target).into_any_element());
            sections.push(preview_query("backoff", resting, none, false, cx));
            sections.push(
                meta_line(
                    summary(results_summary(22, 5, SearchProgress::Idle, false, false)),
                    true,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            sections.push(unreadable_banner(3, None).into_any_element());
            let mut files = backoff_results();
            files.truncate(1);
            sections.extend(preview_tree(files, Some(1), None, None, None, window, cx));
        }
        "scoped" => {
            sections.push(search_header(results_header, false, &target).into_any_element());
            sections.push(scope_chip("src/http".into(), &target, cx).into_any_element());
            sections.push(preview_query("timeout", focused, none, false, cx));
            sections.push(
                meta_line(
                    summary(results_summary(5, 2, SearchProgress::Idle, false, false)),
                    true,
                    &target,
                    cx,
                )
                .into_any_element(),
            );
            sections.extend(preview_tree(
                vec![
                    PreviewFile {
                        file: preview_file("client.rs", "src/http", 4, true),
                        matches: vec![preview_match(
                            18,
                            "const DEFAULT_",
                            "TIMEOUT",
                            ": u64 = 30;",
                        )],
                    },
                    PreviewFile {
                        file: preview_file("pool.rs", "src/http", 1, true),
                        matches: Vec::new(),
                    },
                ],
                None,
                None,
                None,
                None,
                window,
                cx,
            ));
        }
        _ => return None,
    }
    Some(
        panel_surface(cx)
            .w(SEARCH_PANEL_WIDTH)
            .h(px(CELL_HEIGHT))
            .rounded(px(8.0))
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .children(sections),
            )
            .children(footer)
            .children(overlay)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_use_thousands_separators() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(812), "812");
        assert_eq!(format_count(7_210), "7,210");
        assert_eq!(format_count(12_480), "12,480");
        assert_eq!(format_count(1_234_567), "1,234,567");
    }

    #[test]
    fn summary_follows_the_card() {
        assert_eq!(
            results_summary(24, 6, SearchProgress::Idle, false, false),
            "24 results in 6 files"
        );
        assert_eq!(
            results_summary(1, 1, SearchProgress::Idle, false, false),
            "1 result in 1 file"
        );
        assert_eq!(
            results_summary(9, 2, SearchProgress::Streaming, false, false),
            "9 results in 2 files so far…"
        );
        assert_eq!(
            results_summary(6, 2, SearchProgress::WaitingForScan, false, false),
            "6 results in 2 files so far"
        );
        assert_eq!(
            results_summary(10_001, 812, SearchProgress::Idle, true, false),
            "10,001+ results in 812 files"
        );
        assert_eq!(
            results_summary(9_990, 812, SearchProgress::Idle, true, false),
            "10,000+ results in 812 files"
        );
        assert_eq!(
            results_summary(24, 6, SearchProgress::Idle, false, true),
            "Replace 24 in 6 files"
        );
    }

    #[test]
    fn empty_and_no_results_copy() {
        assert_eq!(
            empty_query_subtitle(12_480),
            "Type to search 12,480 files · ⌘⇧F"
        );
        assert_eq!(empty_query_subtitle(0), "Type to search · ⌘⇧F");
        assert_eq!(
            no_results_message("retyr", 12_480),
            "No matches for “retyr” in 12,480 files. Check spelling or include ignored files."
        );
    }

    #[test]
    fn footer_and_banner_copy() {
        assert_eq!(
            searching_footer_text(Some(7_210), 12_480),
            "Searching 7,210 of 12,480 files"
        );
        assert_eq!(
            searching_footer_text(None, 12_480),
            "Searching 12,480 files…"
        );
        assert_eq!(
            index_banner_text(Some(64)),
            "Still mapping this project (64%). Results may be incomplete."
        );
        assert_eq!(
            index_banner_text(None),
            "Still mapping this project. Results may be incomplete."
        );
        assert_eq!(
            unreadable_banner_text(3),
            "3 files couldn't be read (permission denied)."
        );
        assert_eq!(
            unreadable_banner_text(1),
            "1 file couldn't be read (permission denied)."
        );
    }

    #[test]
    fn replace_all_asks_over_fifty_files() {
        assert!(!replace_needs_confirmation(50));
        assert!(replace_needs_confirmation(51));
        assert_eq!(
            replace_confirm_title(312, 64),
            "Replace 312 matches in 64 files?"
        );
        assert_eq!(replace_confirm_title(1, 1), "Replace 1 match in 1 file?");
        assert_eq!(
            replaced_toast_text(312, 64),
            "Replaced 312 matches in 64 files."
        );
    }

    #[test]
    fn regex_errors_name_the_position() {
        assert_eq!(
            describe_regex_error(
                "back(off",
                "Parsing error at position 4: Opening parenthesis without closing parenthesis"
            ),
            "Unclosed group at position 4: back(off"
        );
        assert_eq!(
            describe_regex_error("a{", "Parsing error at position 1: Invalid repeat syntax"),
            "Invalid repeat syntax at position 1: a{"
        );
        assert_eq!(
            describe_regex_error(
                "back(off",
                "Parsing error at position 8: Opening parenthesis without closing parenthesis"
            ),
            "Unclosed group at position 4: back(off"
        );
        assert_eq!(
            describe_regex_error(
                r"\((a[(])(b",
                "Parsing error at position 10: Opening parenthesis without closing parenthesis"
            ),
            r"Unclosed group at position 8: \((a[(])(b"
        );
        assert_eq!(
            describe_regex_error("x", "something else"),
            "something else"
        );
    }

    #[test]
    fn scope_narrows_include_patterns() {
        assert_eq!(scoped_include_patterns(None, &[]), Vec::<String>::new());
        assert_eq!(
            scoped_include_patterns(Some(""), &["*.rs".into()]),
            vec!["*.rs"]
        );
        assert_eq!(
            scoped_include_patterns(Some("src/http"), &[]),
            vec!["src/http"]
        );
        assert_eq!(
            scoped_include_patterns(Some("src/http/"), &["*.rs".into(), "./mod/**".into()]),
            vec!["src/http/*.rs", "src/http/mod/**"]
        );
    }

    #[test]
    fn card_has_twelve_cells() {
        assert_eq!(SEARCH_PANEL_CELLS.len(), 12);
        for (_, width, height) in SEARCH_PANEL_CELLS {
            assert_eq!(*width, 320.0);
            assert_eq!(*height, 430.0);
        }
    }
}
