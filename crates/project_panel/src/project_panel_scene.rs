//! Card scenes for the ProjectPanel and ProjectPanelStates cards. Rows, headers, chips, pills,
//! decorations and footers come from `project_panel_chrome`, the same code the live panel uses;
//! only the tree data is fixed.

use gpui::{AnyElement, FontWeight, Hsla, SharedString};
use ui::{
    HighlightedLabel, InlineNotice, Kbd, LinkText, NoticeKind, SIDEBAR_ROW_HEIGHT, SidebarFooter,
    SidebarPanelHeader, SkeletonRows, prelude::*,
};

use crate::project_panel_chrome::{
    self, FilterScope, FooterState, GitLetter, RootConnection, RootSummary, RowDecoration,
    ScopeCounts,
};

/// Pins phase loaders so goldens don't depend on the animation clock.
const SCENE_PHASE: f32 = 0.25;
const STATE_CELL_WIDTH: f32 = 268.0;
const STATE_CELL_HEIGHT: f32 = 300.0;
const PANEL_CELL_WIDTH: f32 = 320.0;
const PANEL_CELL_HEIGHT: f32 = 560.0;
const INDENT: f32 = 12.0;

pub const PROJECT_PANEL_CELLS: &[(&str, f32, f32)] = &[
    ("default", PANEL_CELL_WIDTH, PANEL_CELL_HEIGHT),
    ("filter", PANEL_CELL_WIDTH, PANEL_CELL_HEIGHT),
    ("packages", PANEL_CELL_WIDTH, PANEL_CELL_HEIGHT),
    ("focused-root", PANEL_CELL_WIDTH, PANEL_CELL_HEIGHT),
];

pub const PROJECT_PANEL_STATES_CELLS: &[(&str, f32, f32)] = &[
    ("hover", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("selected", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("selected-unfocused", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("multi-select", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("keyboard-focus", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("pressed", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("new-file", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("rename", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("rename-error", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("drag-over", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("drag-not-allowed", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("cut", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("agent-writing", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("agent-review", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("git", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("loading", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("no-folder", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("empty-folder", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("no-match", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("permission-denied", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("offline", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("root-missing", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("large-folder", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("not-git", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
    ("context-menu", STATE_CELL_WIDTH, STATE_CELL_HEIGHT),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RowState {
    #[default]
    Normal,
    Hover,
    Selected,
    SelectedInactive,
    Marked,
    KeyboardFocus,
    Pressed,
    DragOver,
    DragInvalid,
    Cut,
    Dimmed,
}

#[derive(Clone, Debug)]
enum RowKind {
    File,
    Folder {
        open: bool,
    },
    Package {
        open: bool,
    },
    Root {
        branch: Option<&'static str>,
        summary: RootSummary,
        open: bool,
    },
    Section,
}

#[derive(Clone, Debug)]
struct Row {
    depth: usize,
    kind: RowKind,
    name: &'static str,
    detail: Option<&'static str>,
    decorations: Vec<RowDecoration>,
    state: RowState,
    error_name: bool,
    strike: bool,
    highlight: &'static str,
    input: Option<RowInput>,
    trailing: Option<&'static str>,
}

#[derive(Clone, Debug)]
struct RowInput {
    text: &'static str,
    selected_stem: bool,
    error: bool,
}

fn row(depth: usize, kind: RowKind, name: &'static str) -> Row {
    Row {
        depth,
        kind,
        name,
        detail: None,
        decorations: Vec::new(),
        state: RowState::Normal,
        error_name: false,
        strike: false,
        highlight: "",
        input: None,
        trailing: None,
    }
}

fn file(depth: usize, name: &'static str) -> Row {
    row(depth, RowKind::File, name)
}

fn folder(depth: usize, name: &'static str, open: bool) -> Row {
    row(depth, RowKind::Folder { open }, name)
}

fn root(name: &'static str, branch: Option<&'static str>, summary: RootSummary, open: bool) -> Row {
    row(
        0,
        RowKind::Root {
            branch,
            summary,
            open,
        },
        name,
    )
}

fn git_root() -> RootSummary {
    RootSummary {
        is_git_repository: true,
        ..RootSummary::default()
    }
}

impl Row {
    fn state(mut self, state: RowState) -> Self {
        self.state = state;
        self
    }
    fn detail(mut self, detail: &'static str) -> Self {
        self.detail = Some(detail);
        self
    }
    fn decorate(mut self, decoration: RowDecoration) -> Self {
        self.decorations.push(decoration);
        self
    }
    fn git(self, letter: GitLetter) -> Self {
        self.decorate(RowDecoration::Git(letter))
    }
    fn errors(mut self, errors: usize) -> Self {
        self.error_name = true;
        self.decorate(RowDecoration::Diagnostics {
            errors,
            warnings: 0,
        })
    }
    /// Conflicts and errors tint the name red even without a diagnostics count.
    fn error_name(mut self) -> Self {
        self.error_name = true;
        self
    }
    fn strike(mut self) -> Self {
        self.strike = true;
        self
    }
    fn highlight(mut self, query: &'static str) -> Self {
        self.highlight = query;
        self
    }
    fn input(mut self, text: &'static str, selected_stem: bool, error: bool) -> Self {
        self.input = Some(RowInput {
            text,
            selected_stem,
            error,
        });
        self
    }
    fn trailing(mut self, text: &'static str) -> Self {
        self.trailing = Some(text);
        self
    }
}

fn chevron(open: bool) -> impl IntoElement {
    Icon::new(if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    })
    .size(IconSize::XSmall)
    .color(Color::Muted)
}

fn render_input(input: &RowInput, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let border = if input.error {
        cx.theme().status().error
    } else {
        moon.accent_human
    };
    let (stem, rest) = match input.text.rfind('.') {
        Some(dot) if input.selected_stem => input.text.split_at(dot),
        _ => (input.text, ""),
    };
    h_flex()
        .flex_1()
        .h(px(20.0))
        .px(px(4.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(border)
        .bg(moon.surface_sunken)
        .text_size(px(13.0))
        .text_color(colors.text)
        .child(
            div()
                .when(input.selected_stem, |this| {
                    this.bg(moon.accent_human_subtle)
                })
                .child(stem),
        )
        .child(rest)
        .into_any_element()
}

fn render_row(row: &Row, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let mut name_color = if row.error_name {
        Color::Error
    } else {
        Color::Default
    };
    let (background, bar, ring): (Option<Hsla>, Option<Hsla>, Option<Hsla>) = match row.state {
        RowState::Hover => (Some(colors.ghost_element_hover), None, None),
        RowState::Selected => (
            Some(colors.ghost_element_selected),
            Some(moon.accent_human),
            None,
        ),
        RowState::SelectedInactive => (Some(moon.ghost_selected_inactive), None, None),
        RowState::Marked => (Some(colors.ghost_element_selected), None, None),
        RowState::KeyboardFocus => (None, None, Some(colors.border_focused)),
        RowState::Pressed => (
            Some(colors.ghost_element_active),
            Some(moon.accent_human),
            None,
        ),
        RowState::DragOver => (
            Some(moon.accent_human_subtle),
            None,
            Some(moon.accent_human),
        ),
        RowState::DragInvalid => (
            Some(cx.theme().status().error_background.opacity(0.25)),
            None,
            None,
        ),
        RowState::Cut | RowState::Dimmed => {
            name_color = Color::Muted;
            (None, None, None)
        }
        RowState::Normal => (None, None, None),
    };
    let dimmed = matches!(row.state, RowState::Cut | RowState::Dimmed);
    let is_header = matches!(row.kind, RowKind::Root { .. } | RowKind::Section);
    let height = if matches!(row.kind, RowKind::Root { .. }) {
        project_panel_chrome::ROOT_HEADER_HEIGHT
    } else {
        SIDEBAR_ROW_HEIGHT
    };
    let leading: AnyElement = match &row.kind {
        RowKind::File => h_flex()
            .gap(px(4.0))
            .pl(px(16.0))
            .child(
                Icon::new(IconName::File)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element(),
        RowKind::Folder { open } => h_flex()
            .gap(px(4.0))
            .child(chevron(*open))
            .child(
                Icon::new(if *open {
                    IconName::FolderOpen
                } else {
                    IconName::Folder
                })
                .size(IconSize::Small)
                .color(Color::Muted),
            )
            .into_any_element(),
        RowKind::Package { open } => h_flex()
            .gap(px(4.0))
            .child(chevron(*open))
            .child(
                Icon::new(IconName::Box)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element(),
        RowKind::Root { open, .. } => chevron(*open).into_any_element(),
        RowKind::Section => chevron(false).into_any_element(),
    };
    let label: AnyElement = if let Some(input) = &row.input {
        render_input(input, cx)
    } else {
        match &row.kind {
            RowKind::Root { branch, .. } => project_panel_chrome::root_header_label(
                SharedString::new_static(row.name),
                branch.map(SharedString::new_static),
                dimmed,
                cx,
            )
            .into_any_element(),
            RowKind::Section => ui::overline_label(row.name, colors.text_muted).into_any_element(),
            RowKind::Package { .. } => div()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text)
                .child(row.name)
                .into_any_element(),
            _ => h_flex()
                .min_w_0()
                .gap(px(6.0))
                .child(
                    HighlightedLabel::new(
                        row.name,
                        project_panel_chrome::filter_highlight(row.name, row.highlight),
                    )
                    .single_line()
                    .color(name_color)
                    .when(row.strike, |this| this.strikethrough())
                    .when(row.state == RowState::Cut, |this| this.italic()),
                )
                .when_some(row.detail, |this, detail| {
                    this.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(colors.text_muted)
                            .truncate()
                            .child(detail),
                    )
                })
                .into_any_element(),
        }
    };
    let end: Option<AnyElement> = match (&row.kind, row.state) {
        (RowKind::Root { summary, .. }, _) if row.trailing.is_none() => {
            Some(project_panel_chrome::root_summary_pills(summary, cx).into_any_element())
        }
        (_, RowState::Hover) if !row.decorations.is_empty() || row.trailing.is_none() => Some(
            div()
                .px(px(3.0))
                .rounded(px(3.0))
                .bg(colors.ghost_element_active)
                .child(
                    Icon::new(IconName::Ellipsis)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .into_any_element(),
        ),
        _ => {
            let (shown, _) = project_panel_chrome::pick_decorations(row.decorations.clone());
            match row.trailing {
                Some(trailing) => Some(
                    div()
                        .text_size(px(11.0))
                        .text_color(colors.text_muted)
                        .child(trailing)
                        .into_any_element(),
                ),
                None if !shown.is_empty() => Some(
                    project_panel_chrome::decoration_column(&shown, Some(SCENE_PHASE), cx)
                        .into_any_element(),
                ),
                None => None,
            }
        }
    };
    h_flex()
        .relative()
        .h(height)
        .w_full()
        .pl(px(12.0 + INDENT * row.depth as f32))
        .pr(px(10.0))
        .gap(px(6.0))
        .when_some(background, |this, background| this.bg(background))
        .when_some(ring, |this, ring| this.border_1().border_color(ring))
        .when(dimmed, |this| this.opacity(0.55))
        .when(is_header && row.depth == 0, |this| this.mt(px(2.0)))
        .when_some(bar, |this, bar| {
            this.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .h_full()
                    .w(px(2.0))
                    .bg(bar),
            )
        })
        .child(leading)
        .child(div().flex_1().min_w_0().child(label))
        .children(end)
        .into_any_element()
}

fn icon_action(icon: IconName) -> AnyElement {
    div()
        .p(px(3.0))
        .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
        .into_any_element()
}

fn panel_header(name: &'static str, roots: usize, unit: &'static str, cx: &App) -> AnyElement {
    SidebarPanelHeader::new()
        .start_slot(project_panel_chrome::switcher_title(
            SharedString::new_static(name),
            roots,
            unit,
            cx,
        ))
        .end_slot(icon_action(IconName::File))
        .end_slot(icon_action(IconName::Folder))
        .end_slot(icon_action(IconName::ListCollapse))
        .end_slot(icon_action(IconName::Ellipsis))
        .into_any_element()
}

fn static_filter(text: Option<&'static str>, focused: bool, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let input = match text {
        Some(text) => h_flex()
            .text_color(colors.text)
            .child(text)
            .child(div().w(px(2.0)).h(px(15.0)).bg(colors.editor_foreground))
            .into_any_element(),
        None => div()
            .text_color(colors.text_placeholder)
            .child("Filter files")
            .into_any_element(),
    };
    div()
        .px(px(8.0))
        .pb(px(6.0))
        .child(project_panel_chrome::filter_field(
            input,
            focused,
            text.is_some(),
            Some(Kbd::new("⌥⌘F").into_any_element()),
            false,
            cx,
        ))
        .into_any_element()
}

fn footer(state: FooterState) -> AnyElement {
    let footer = SidebarFooter::new(state.start_text());
    let footer = if state.is_loading() {
        footer.loading("scene-footer", Some(SCENE_PHASE))
    } else {
        footer
    };
    footer
        .when_some(state.end_text(), |footer, end| footer.end(end))
        .into_any_element()
}

struct Panel {
    header: AnyElement,
    above_rows: Vec<AnyElement>,
    rows: Vec<Row>,
    below_rows: Vec<AnyElement>,
    footer: Option<AnyElement>,
    overlay: Option<AnyElement>,
}

impl Panel {
    fn new(header: AnyElement, rows: Vec<Row>) -> Self {
        Self {
            header,
            above_rows: Vec::new(),
            rows,
            below_rows: Vec::new(),
            footer: None,
            overlay: None,
        }
    }
    fn above(mut self, element: impl IntoElement) -> Self {
        self.above_rows.push(element.into_any_element());
        self
    }
    fn below(mut self, element: impl IntoElement) -> Self {
        self.below_rows.push(element.into_any_element());
        self
    }
    fn footer(mut self, footer: AnyElement) -> Self {
        self.footer = Some(footer);
        self
    }
    fn overlay(mut self, overlay: impl IntoElement) -> Self {
        self.overlay = Some(overlay.into_any_element());
        self
    }

    fn render(self, cx: &App) -> AnyElement {
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();
        v_flex()
            .relative()
            .size_full()
            .rounded(px(8.0))
            .border_1()
            .border_color(colors.border_variant)
            .bg(moon.surface_panel)
            .overflow_hidden()
            .child(self.header)
            .children(self.above_rows)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .children(self.rows.iter().map(|row| render_row(row, cx)))
                    .children(self.below_rows),
            )
            .children(self.footer)
            .children(self.overlay)
            .into_any_element()
    }
}

fn moon_core_rows() -> Vec<Row> {
    vec![
        root("moon-core", Some("main"), RootSummary::default(), true),
        folder(1, "src / http", true),
        file(2, "client.rs"),
        file(2, "retry.rs"),
        file(2, "policy.rs"),
    ]
}

fn plain_header(cx: &App) -> AnyElement {
    panel_header("moon-core", 1, "roots", cx)
}

fn with_row(mut rows: Vec<Row>, index: usize, update: impl FnOnce(Row) -> Row) -> Vec<Row> {
    if let Some(row) = rows.get(index).cloned() {
        rows[index] = update(row);
    }
    rows
}

fn centered(element: impl IntoElement) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.0))
        .child(element)
        .into_any_element()
}

fn context_menu(cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let item = |label: &'static str, key: &'static str, color: Option<Hsla>, selected: bool| {
        h_flex()
            .h(px(26.0))
            .px(px(8.0))
            .rounded(px(4.0))
            .justify_between()
            .when(selected, |this| this.bg(colors.ghost_element_selected))
            .text_size(px(13.0))
            .text_color(color.unwrap_or(colors.text))
            .child(label)
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(colors.text_muted)
                    .child(key),
            )
    };
    let separator = || div().h(px(1.0)).my(px(4.0)).bg(colors.border_variant);
    v_flex()
        .absolute()
        .top(px(76.0))
        .left(px(40.0))
        .w(px(208.0))
        .p(px(4.0))
        .rounded(px(10.0))
        .bg(moon.surface_elevated)
        .border_1()
        .border_color(colors.border_variant)
        .shadow_md()
        .child(
            h_flex()
                .h(px(26.0))
                .px(px(8.0))
                .gap(px(6.0))
                .justify_between()
                .text_size(px(13.0))
                .child(
                    h_flex()
                        .gap(px(6.0))
                        .child(div().text_color(moon.accent_agent).child("⊚"))
                        .child(
                            div()
                                .text_color(colors.text)
                                .child("Ask agent about retry.rs"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(colors.text_muted)
                        .child("⌘I"),
                ),
        )
        .child(item("Add to agent context", "", None, false))
        .child(separator())
        .child(item("New file…", "A", None, false))
        .child(item("Rename", "↵", None, true))
        .child(item("Copy path", "⌥⌘C", None, false))
        .child(item("Reveal in Finder", "⌥⌘R", None, false))
        .child(separator())
        .child(item(
            "Move to Trash",
            "⌘⌫",
            Some(cx.theme().status().error),
            false,
        ))
        .into_any_element()
}

fn button(label: &'static str, key: Option<&'static str>, filled: bool, cx: &App) -> AnyElement {
    let moon = cx.theme().moon();
    let colors = cx.theme().colors();
    h_flex()
        .h(px(24.0))
        .px(px(10.0))
        .gap(px(6.0))
        .rounded(px(6.0))
        .when(filled, |this| {
            this.bg(moon.accent_human).text_color(moon.text_on_accent)
        })
        .when(!filled, |this| {
            this.border_1()
                .border_color(colors.border_variant)
                .text_color(colors.text)
        })
        .text_size(px(13.0))
        .child(label)
        .when_some(key, |this, key| this.child(Kbd::new(key)))
        .into_any_element()
}

fn ghost_text(label: &'static str, cx: &App) -> AnyElement {
    div()
        .text_size(px(13.0))
        .text_color(cx.theme().colors().text_muted)
        .child(label)
        .into_any_element()
}

fn state_cell(id: &str, cx: &App) -> Option<AnyElement> {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let base = moon_core_rows();
    let panel = match id {
        "hover" => {
            let rows = with_row(base, 3, |row| row.state(RowState::Hover));
            let tooltip = div()
                .absolute()
                .top(px(158.0))
                .left(px(60.0))
                .w(px(166.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(cx.theme().moon().surface_elevated)
                .text_size(px(11.0))
                .text_color(colors.text)
                .child("~/code/moon-core/src/http/retry.rs");
            Panel::new(plain_header(cx), rows).overlay(tooltip)
        }
        "selected" => Panel::new(
            plain_header(cx),
            with_row(base, 3, |row| {
                row.state(RowState::Selected).git(GitLetter::Added)
            }),
        ),
        "selected-unfocused" => Panel::new(
            plain_header(cx),
            with_row(base, 3, |row| {
                row.state(RowState::SelectedInactive).git(GitLetter::Added)
            }),
        ),
        "multi-select" => {
            let mut rows = base;
            rows.push(file(2, "mod.rs"));
            for index in 2..5 {
                rows = with_row(rows, index, |row| row.state(RowState::Marked));
            }
            let header = SidebarPanelHeader::new()
                .start_slot(project_panel_chrome::selected_count_title(3, cx))
                .end_slot(icon_action(IconName::Close))
                .into_any_element();
            Panel::new(header, rows).below(
                h_flex()
                    .px(px(12.0))
                    .pt(px(8.0))
                    .gap(px(10.0))
                    .child(button("Add to agent", None, false, cx))
                    .child(
                        h_flex()
                            .gap(px(6.0))
                            .child(ghost_text("Move to Trash", cx))
                            .child(Kbd::new("⌘⌫")),
                    ),
            )
        }
        "keyboard-focus" => Panel::new(
            plain_header(cx),
            with_row(base, 3, |row| row.state(RowState::KeyboardFocus)),
        ),
        "pressed" => {
            let rows = vec![
                root("moon-core", Some("main"), RootSummary::default(), true),
                folder(1, "src / http", true),
                file(2, "client.rs")
                    .state(RowState::Pressed)
                    .trailing("preview"),
                file(2, "retry.rs"),
            ];
            Panel::new(plain_header(cx), rows)
        }
        "new-file" => {
            let mut rows = base;
            rows.insert(3, file(2, "untitled.rs").input("untitled.rs", true, false));
            rows.truncate(5);
            Panel::new(plain_header(cx), rows)
        }
        "rename" => Panel::new(
            plain_header(cx),
            with_row(base, 3, |row| row.input("retry.rs", true, false)),
        ),
        "rename-error" => {
            let rows = vec![
                root("moon-core", Some("main"), RootSummary::default(), true),
                folder(1, "src / http", true),
                file(2, "client.rs").input("client.rs", false, true),
            ];
            Panel::new(plain_header(cx), rows)
                .below(
                    div()
                        .mx(px(24.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .bg(status.error_background.opacity(0.35))
                        .text_size(px(11.0))
                        .text_color(status.error)
                        .child("A file named client.rs already exists here."),
                )
                .below(render_row(&file(2, "policy.rs"), cx))
        }
        "drag-over" => {
            let rows = vec![
                root("moon-core", Some("main"), RootSummary::default(), true),
                folder(1, "src / http", true),
                file(2, "client.rs"),
                folder(2, "tests", false).state(RowState::DragOver),
                file(1, "Cargo.toml"),
            ];
            Panel::new(plain_header(cx), rows).overlay(drag_ghost("retry.rs", "move", false, cx))
        }
        "drag-not-allowed" => {
            let rows = vec![
                root("moon-core", Some("main"), RootSummary::default(), true),
                folder(1, "src / http", true).state(RowState::DragInvalid),
                file(2, "client.rs"),
                folder(2, "tests", false),
            ];
            Panel::new(plain_header(cx), rows).overlay(drag_ghost(
                "Can't move a folder into itself",
                "",
                true,
                cx,
            ))
        }
        "cut" => Panel::new(
            plain_header(cx),
            with_row(base, 3, |row| row.state(RowState::Cut)),
        )
        .below(
            div()
                .px(px(12.0))
                .pt(px(8.0))
                .text_size(px(11.0))
                .text_color(colors.text_muted)
                .child("1 file cut · ⌘V to move here"),
        ),
        "agent-writing" => Panel::new(
            plain_header(cx),
            vec![
                root("moon-core", Some("main"), RootSummary::default(), true),
                folder(1, "src / http", true),
                file(2, "client.rs")
                    .git(GitLetter::Modified)
                    .decorate(RowDecoration::AgentUnreviewed),
                file(2, "retry.rs").decorate(RowDecoration::AgentWriting),
                file(2, "policy.rs"),
            ],
        ),
        "agent-review" => Panel::new(
            plain_header(cx),
            vec![
                root(
                    "moon-core",
                    Some("main"),
                    RootSummary {
                        agent: 3,
                        is_git_repository: true,
                        ..RootSummary::default()
                    },
                    true,
                ),
                folder(1, "src", false).decorate(RowDecoration::RollUp),
                folder(1, "tests", true),
                file(2, "retry_test.rs")
                    .git(GitLetter::Added)
                    .decorate(RowDecoration::AgentUnreviewed),
                file(1, "Cargo.toml")
                    .git(GitLetter::Modified)
                    .decorate(RowDecoration::AgentUnreviewed),
            ],
        ),
        "git" => Panel::new(
            plain_header(cx),
            vec![
                root("moon-core", Some("main"), RootSummary::default(), true),
                folder(1, "src / http", true),
                file(2, "client.rs").git(GitLetter::Modified),
                file(2, "retry.rs").git(GitLetter::Added),
                file(2, "old_client.rs").git(GitLetter::Deleted).strike(),
                file(2, "policy.rs").git(GitLetter::Conflict).error_name(),
            ],
        ),
        "loading" => Panel::new(
            plain_header(cx),
            vec![root(
                "moon-core",
                Some("main"),
                RootSummary::default(),
                true,
            )],
        )
        .below(SkeletonRows::new(6))
        .footer(footer(FooterState::Scanning { files: 2140 })),
        "no-folder" => {
            let header = SidebarPanelHeader::new().title("Files").into_any_element();
            Panel::new(header, Vec::new()).below(centered(
                project_panel_chrome::no_folder_empty_state(
                    button("Open folder", Some("⌘O"), true, cx),
                    ghost_text("Clone repository", cx),
                ),
            ))
        }
        "empty-folder" => Panel::new(
            panel_header("new-app", 1, "roots", cx),
            vec![root("new-app", Some("main"), RootSummary::default(), true)],
        )
        .below(centered(project_panel_chrome::empty_folder_state(
            button("New file", Some("⌘N"), false, cx),
            ghost_text("Ask an agent to scaffold", cx),
        ))),
        "no-match" => Panel::new(plain_header(cx), Vec::new())
            .above(static_filter(Some("retyr"), true, cx))
            .below(centered(project_panel_chrome::no_match_state(
                "retyr",
                button("Search contents", Some("⌘⇧F"), false, cx),
            ))),
        "permission-denied" => Panel::new(
            plain_header(cx),
            vec![
                root("moon-core", Some("main"), RootSummary::default(), true),
                folder(1, "private", false).trailing("🔒"),
            ],
        )
        .below(
            div().px(px(8.0)).py(px(4.0)).child(
                InlineNotice::new(
                    NoticeKind::Warning,
                    "Moon can't read private/. Permission denied.",
                )
                .action(LinkText::new("grant", "Grant access…"))
                .action(LinkText::new("hide", "Hide folder")),
            ),
        )
        .below(render_row(&folder(1, "src", false), cx)),
        "offline" => Panel::new(
            plain_header(cx),
            vec![root(
                "dev-box:~/api",
                None,
                RootSummary {
                    connection: RootConnection::Offline,
                    ..RootSummary::default()
                },
                true,
            )],
        )
        .below(
            div().px(px(8.0)).py(px(4.0)).child(
                InlineNotice::new(
                    NoticeKind::Error,
                    "Lost connection to dev-box. Reconnecting in 8s…",
                )
                .icon(IconName::Disconnected)
                .action(LinkText::new("reconnect", "Reconnect now"))
                .action(LinkText::new("offline", "Work offline")),
            ),
        )
        .below(render_row(
            &folder(1, "src", false).state(RowState::Dimmed),
            cx,
        ))
        .below(render_row(
            &file(1, "package.json").state(RowState::Dimmed),
            cx,
        )),
        "root-missing" => Panel::new(
            plain_header(cx),
            vec![root(
                "old-service",
                None,
                RootSummary {
                    connection: RootConnection::Missing,
                    ..RootSummary::default()
                },
                false,
            )],
        )
        .below(
            div().px(px(8.0)).py(px(4.0)).child(
                InlineNotice::new(NoticeKind::Warning, "~/code/old-service no longer exists.")
                    .action(LinkText::new("locate", "Locate…"))
                    .action(LinkText::new("remove", "Remove from workspace")),
            ),
        ),
        "large-folder" => {
            let indent = px(INDENT);
            Panel::new(
                plain_header(cx),
                vec![
                    folder(0, "assets", true),
                    folder(1, "icons", true),
                    file(2, "icon-0498.svg"),
                    file(2, "icon-0499.svg"),
                    file(2, "icon-0500.svg"),
                ],
            )
            .below(project_panel_chrome::show_more_row(
                2684,
                2,
                indent,
                LinkText::new("show-more", "Show 500 more"),
                cx,
            ))
            .below(render_row(&folder(1, "fonts", false), cx))
        }
        "not-git" => Panel::new(
            plain_header(cx),
            vec![
                folder(0, "notes", true),
                file(1, "ideas.md"),
                file(1, "todo.md"),
            ],
        )
        .footer(
            SidebarFooter::new(FooterState::NotGitRepository.start_text())
                .end(LinkText::new("init", "Initialize"))
                .into_any_element(),
        ),
        "context-menu" => Panel::new(
            plain_header(cx),
            with_row(base, 3, |row| row.state(RowState::Selected)),
        )
        .overlay(context_menu(cx)),
        _ => return None,
    };
    Some(panel.render(cx))
}

fn drag_ghost(label: &'static str, detail: &'static str, invalid: bool, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    h_flex()
        .absolute()
        .top(px(118.0))
        .left(px(if invalid { 40.0 } else { 100.0 }))
        .px(px(8.0))
        .py(px(3.0))
        .gap(px(6.0))
        .rounded(px(6.0))
        .bg(cx.theme().moon().surface_elevated)
        .text_size(px(12.0))
        .when(invalid, |this| {
            this.text_color(status.error).child(
                Icon::new(IconName::Close)
                    .size(IconSize::XSmall)
                    .color(Color::Error),
            )
        })
        .when(!invalid, |this| {
            this.text_color(colors.text).child(
                Icon::new(IconName::File)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
        })
        .child(label)
        .when(!detail.is_empty(), |this| {
            this.child(
                div()
                    .text_size(px(11.0))
                    .text_color(colors.text_muted)
                    .child(detail),
            )
        })
        .into_any_element()
}

fn panel_cell(id: &str, cx: &App) -> Option<AnyElement> {
    let colors = cx.theme().colors();
    let panel = match id {
        "default" => Panel::new(
            panel_header("moon-core", 3, "roots", cx),
            vec![
                row(0, RowKind::Section, "Pinned").trailing("2"),
                file(1, "client.rs").detail("http").git(GitLetter::Modified).decorate(RowDecoration::AgentUnreviewed),
                file(1, "Cargo.toml").detail("moon-core"),
                root(
                    "moon-core",
                    Some("main"),
                    RootSummary {
                        modified: 4,
                        agent: 2,
                        errors: 1,
                        is_git_repository: true,
                        connection: RootConnection::Local,
                    },
                    true,
                ),
                folder(1, ".moon", false),
                folder(1, "src / http", true).decorate(RowDecoration::RollUp),
                file(2, "client.rs")
                    .state(RowState::Selected)
                    .git(GitLetter::Modified)
                    .decorate(RowDecoration::AgentUnreviewed),
                file(2, "retry.rs").git(GitLetter::Added).decorate(RowDecoration::AgentWriting),
                file(2, "policy.rs").errors(2).git(GitLetter::Modified),
                folder(1, "src", true),
                file(2, "lib.rs"),
                file(2, "main.rs").state(RowState::Hover),
                folder(1, "target", false).state(RowState::Dimmed).detail("ignored"),
                file(1, "Cargo.toml"),
                file(1, "README.md").git(GitLetter::Modified),
                root("moon-docs", Some("main"), git_root(), false),
                root(
                    "dev-box:~/api",
                    None,
                    RootSummary {
                        connection: RootConnection::Connected,
                        ..RootSummary::default()
                    },
                    false,
                ),
                row(0, RowKind::Section, "NPM scripts").trailing("extension"),
                row(0, RowKind::Section, "Test explorer").trailing("extension"),
            ],
        )
        .above(static_filter(None, false, cx))
        .footer(footer(FooterState::Indexed {
            files: 12480,
            roots: 3,
        })),
        "filter" => Panel::new(
            panel_header("moon-core", 3, "roots", cx),
            vec![
                root("moon-core", Some("main"), RootSummary::default(), true).trailing("4 of 7"),
                folder(1, "src / http", true),
                file(2, "retry.rs")
                    .highlight("retry")
                    .state(RowState::Selected)
                    .git(GitLetter::Added)
                    .decorate(RowDecoration::AgentUnreviewed),
                file(2, "client.rs")
                    .detail("uses retry")
                    .git(GitLetter::Modified)
                    .decorate(RowDecoration::AgentUnreviewed),
                folder(1, "tests", true),
                file(2, "retry_test.rs").highlight("retry").git(GitLetter::Added),
                root("moon-docs", Some("main"), git_root(), true).trailing("1 of 1"),
                folder(1, "guides", true),
                file(2, "retry-policy.md").highlight("retry").git(GitLetter::Modified),
                root("dev-box:~/api", None, RootSummary::default(), false).trailing("no matches"),
            ],
        )
        .above(static_filter(Some("retry"), true, cx))
        .above(div().px(px(8.0)).pb(px(6.0)).child(project_panel_chrome::scope_chips(
            FilterScope::Changed,
            ScopeCounts {
                changed: 7,
                agent: 3,
                problems: 2,
            },
            |_, _, _| {},
        )))
        .below(
            v_flex()
                .px(px(12.0))
                .pt(px(12.0))
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .line_height(px(16.0))
                        .text_color(colors.text_muted)
                        .child("Filter keeps ancestors, highlights the match, and searches names only. ↵ opens, ⌘↵ opens to the side, esc clears."),
                )
                .child(LinkText::new("search-contents", "Search contents for “retry”")),
        )
        .footer(footer(FooterState::Filtered {
            matches: 4,
            scope: FilterScope::Changed,
        })),
        "packages" => {
            let package = |name: &'static str, open: bool| row(1, RowKind::Package { open }, name);
            Panel::new(
                panel_header("acme", 42, "packages", cx),
                vec![
                    row(0, RowKind::Section, "Packages").trailing("42 · pnpm workspace"),
                    package("apps / web", true)
                        .git(GitLetter::Modified)
                        .decorate(RowDecoration::AgentUnreviewed),
                    folder(2, "src / app / (dashboard)", true),
                    folder(3, "settings", true),
                    file(4, "page.tsx")
                        .state(RowState::Selected)
                        .git(GitLetter::Modified)
                        .decorate(RowDecoration::AgentUnreviewed),
                    file(4, "layout.tsx"),
                    file(4, "billing-form.tsx").git(GitLetter::Modified),
                    folder(3, "projects", false),
                    file(2, "package.json").detail("@acme/web"),
                    package("apps / api", false).errors(4),
                    package("packages / ui", false).git(GitLetter::Modified),
                    package("packages / config", false),
                    package("packages / db", false),
                ],
            )
            .above(
                h_flex()
                    .px(px(8.0))
                    .pb(px(6.0))
                    .gap(px(4.0))
                    .child(ui::ToggleChip::new("view-tree", "Tree"))
                    .child(ui::ToggleChip::new("view-packages", "Packages").selected(true))
                    .child(ui::ToggleChip::new("view-changed", "Changed")),
            )
            .above(static_filter(None, false, cx))
            .below(project_panel_chrome::show_more_row(
                36,
                0,
                px(INDENT),
                LinkText::new("more-packages", "Show 36 more packages"),
                cx,
            ))
            .below(render_row(&row(0, RowKind::Section, "Workspace files").trailing("6"), cx))
            .footer(footer(FooterState::Scanning { files: 38210 }))
        }
        "focused-root" => Panel::new(
            panel_header("client-work", 14, "roots", cx),
            vec![
                folder(0, "src", true),
                folder(1, "invoices", true),
                file(2, "generate.ts").state(RowState::Selected),
                file(2, "pdf.ts"),
                file(1, "webhooks.ts"),
            ],
        )
        .above(static_filter(None, false, cx))
        .above(project_panel_chrome::focused_root_crumb(
            "billing-service".into(),
            h_flex()
                .gap(px(4.0))
                .text_color(cx.theme().moon().accent_human_text)
                .child(Icon::new(IconName::ChevronLeft).size(IconSize::XSmall).color(Color::Accent))
                .child("All roots"),
            cx,
        ))
        .overlay(root_switcher(cx))
        .footer(footer(FooterState::FocusedRoot { roots: 14 })),
        _ => return None,
    };
    Some(panel.render(cx))
}

fn root_switcher(cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let entry = |label: &'static str, selected: bool| {
        h_flex()
            .h(px(26.0))
            .px(px(8.0))
            .rounded(px(4.0))
            .when(selected, |this| this.bg(colors.ghost_element_selected))
            .text_size(px(13.0))
            .text_color(colors.text)
            .child(label)
    };
    v_flex()
        .absolute()
        .top(px(210.0))
        .left(px(12.0))
        .w(px(292.0))
        .p(px(4.0))
        .rounded(px(10.0))
        .bg(moon.surface_elevated)
        .border_1()
        .border_color(colors.border_variant)
        .shadow_md()
        .child(
            div().p(px(4.0)).child(project_panel_chrome::filter_field(
                div()
                    .text_color(colors.text_placeholder)
                    .child("Find a root")
                    .into_any_element(),
                false,
                false,
                None,
                false,
                cx,
            )),
        )
        .child(
            div()
                .px(px(8.0))
                .pt(px(6.0))
                .child(ui::overline_label("Recently used", colors.text_muted)),
        )
        .child(entry("billing-service", true))
        .child(entry("auth-gateway", false))
        .child(entry("web-frontend", false))
        .child(
            div()
                .px(px(8.0))
                .pt(px(6.0))
                .child(ui::overline_label("All roots · 14", colors.text_muted)),
        )
        .child(entry("analytics-jobs", false))
        .child(entry("api-docs", false))
        .child(entry("… 9 more", false))
        .child(div().h(px(1.0)).my(px(4.0)).bg(colors.border_variant))
        .child(entry("Add folder to workspace…", false))
        .child(entry("Manage roots…", false))
        .into_any_element()
}

/// A cell of the ProjectPanel card.
pub fn project_panel_cell(id: &str, _window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    panel_cell(id, cx)
}

/// A cell of the ProjectPanelStates card.
pub fn project_panel_states_cell(
    id: &str,
    _window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    state_cell(id, cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_card_has_25_cells() {
        assert_eq!(PROJECT_PANEL_STATES_CELLS.len(), 25);
        assert_eq!(PROJECT_PANEL_CELLS.len(), 4);
    }

    #[gpui::test]
    fn every_cell_renders(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            settings::init(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            for (id, _, _) in PROJECT_PANEL_CELLS {
                assert!(panel_cell(id, cx).is_some(), "{id}");
            }
            for (id, _, _) in PROJECT_PANEL_STATES_CELLS {
                assert!(state_cell(id, cx).is_some(), "{id}");
            }
        });
    }
}
