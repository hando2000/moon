use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, Div, ElementId, FontWeight, Hsla, InteractiveElement,
    IntoElement, ParentElement, Pixels, RenderOnce, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};
use recent_projects::{
    ProjectSwitcherSection, project_switcher_footer_labels, project_switcher_section_title,
};
use theme::ActiveTheme;
use ui::{Kbd, SkeletonRows, StyledExt, Tooltip, prelude::*};

pub const POPOVER_WIDTH: Pixels = px(300.0);
pub const POPOVER_RADIUS: Pixels = px(10.0);
pub const POPOVER_OPEN_DURATION: Duration = ui::MoonDuration::SWIFT;
pub const POPOVER_CLOSE_DURATION: Duration = Duration::from_millis(120);
const ACCOUNT_MENU_WIDTH: Pixels = px(260.0);
const LANGUAGE_MODE_WIDTH: Pixels = px(240.0);
const MENU_ROW_HEIGHT: Pixels = px(26.0);
const PROJECT_BUTTON_HEIGHT: Pixels = px(28.0);

/// The cells this crate draws for the WorkspaceControls card: id, width, height.
pub const TITLE_CONTROLS_CELLS: &[(&str, f32, f32)] = &[
    ("project-button", 420.0, 52.0),
    ("project-switcher", 324.0, 360.0),
    ("project-switcher-loading", 324.0, 170.0),
    ("branch-picker", 324.0, 260.0),
    ("branch-switch-changes", 324.0, 100.0),
    ("account-menu", 284.0, 220.0),
    ("language-server", 284.0, 150.0),
    ("language-mode", 264.0, 180.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectButtonState {
    Rest,
    Hover,
    Open,
}

/// The title bar's project button: ☆ name ⌄. Opens the project switcher (⌃⌥P).
#[derive(IntoElement)]
pub struct ProjectButton {
    id: ElementId,
    name: SharedString,
    muted: bool,
    open: bool,
    forced_hover: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> gpui::AnyView + 'static>>,
}

impl ProjectButton {
    pub fn new(id: impl Into<ElementId>, name: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            muted: false,
            open: false,
            forced_hover: false,
            on_click: None,
            tooltip: None,
        }
    }

    /// Draws a fixed state, for previews.
    pub fn state(mut self, state: ProjectButtonState) -> Self {
        self.open = state == ProjectButtonState::Open;
        self.forced_hover = state == ProjectButtonState::Hover;
        self
    }

    /// No project open: the name reads as a hint, not a title.
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    pub fn tooltip(
        mut self,
        tooltip: impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static,
    ) -> Self {
        self.tooltip = Some(Box::new(tooltip));
        self
    }
}

impl Clickable for ProjectButton {
    fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    fn cursor_style(self, _cursor_style: CursorStyle) -> Self {
        self
    }
}

impl Toggleable for ProjectButton {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }
}

impl RenderOnce for ProjectButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let tertiary = colors.text_placeholder;
        let hover = colors.ghost_element_hover;
        let background = if self.open {
            Some(colors.ghost_element_active)
        } else if self.forced_hover {
            Some(hover)
        } else {
            None
        };
        h_flex()
            .id(self.id)
            .flex_none()
            .h(PROJECT_BUTTON_HEIGHT)
            .px(px(8.0))
            .gap(px(6.0))
            .items_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .text_size(px(13.0))
            .whitespace_nowrap()
            .text_color(if self.muted {
                colors.text_muted
            } else {
                colors.text
            })
            .map(|this| match background {
                Some(background) => this.bg(background),
                None => this.hover(move |style| style.bg(hover)),
            })
            .child(
                Icon::new(IconName::Star)
                    .size(IconSize::Custom(rems_from_px(px(12.0))))
                    .color(Color::Custom(tertiary)),
            )
            .child(div().font_weight(FontWeight::MEDIUM).child(self.name))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(IconSize::Custom(rems_from_px(px(10.0))))
                    .color(Color::Custom(tertiary)),
            )
            .when_some(self.on_click, |this, handler| this.on_click(handler))
            .when_some(self.tooltip, |this, tooltip| this.tooltip(tooltip))
    }
}

/// The surface every title bar and status bar popover shares: radius 10, elevation 3.
pub fn popover_surface(width: Pixels, cx: &App) -> Div {
    v_flex()
        .w(width)
        .p(px(4.0))
        .elevation_3(cx)
        .rounded(POPOVER_RADIUS)
        .bg(cx.theme().moon().surface_elevated)
        .font_ui(cx)
        .text_size(px(13.0))
        .overflow_hidden()
}

pub fn popover_search_field(
    placeholder: impl Into<SharedString>,
    shortcut: Option<SharedString>,
    cx: &App,
) -> Div {
    let colors = cx.theme().colors();
    h_flex()
        .h(px(28.0))
        .mx(px(2.0))
        .mt(px(2.0))
        .mb(px(6.0))
        .pl(px(8.0))
        .pr(px(6.0))
        .gap(px(6.0))
        .items_center()
        .rounded(px(6.0))
        .bg(cx.theme().moon().surface_sunken)
        .border_1()
        .border_color(colors.border_variant)
        .text_color(colors.text_placeholder)
        .child(
            Icon::new(IconName::MagnifyingGlass)
                .size(IconSize::Custom(rems_from_px(px(12.0))))
                .color(Color::Custom(colors.text_placeholder)),
        )
        .child(div().flex_1().child(placeholder.into()))
        .when_some(shortcut, |this, shortcut| this.child(Kbd::new(shortcut)))
}

pub fn popover_section_title(title: impl Into<SharedString>, cx: &App) -> Div {
    let title: SharedString = title.into();
    div()
        .px(px(8.0))
        .pt(px(6.0))
        .pb(px(2.0))
        .text_size(px(10.0))
        .line_height(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().colors().text_placeholder)
        .child(SharedString::from(title.to_uppercase()))
}

pub fn popover_separator(cx: &App) -> Div {
    div()
        .h(px(1.0))
        .mx(px(6.0))
        .my(px(4.0))
        .bg(cx.theme().colors().border_variant)
}

/// One 26px row: label left, tertiary detail or keycap right.
pub fn popover_row(
    label: impl IntoElement,
    detail: Option<SharedString>,
    highlighted: bool,
    cx: &App,
) -> Div {
    let colors = cx.theme().colors();
    h_flex()
        .h(MENU_ROW_HEIGHT)
        .px(px(8.0))
        .items_center()
        .rounded(px(6.0))
        .text_color(colors.text)
        .when(highlighted, |this| this.bg(colors.ghost_element_hover))
        .child(label)
        .child(div().flex_1())
        .when_some(detail, |this, detail| {
            this.child(
                div()
                    .text_size(px(11.0))
                    .text_color(colors.text_placeholder)
                    .child(detail),
            )
        })
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwitcherRow {
    pub name: SharedString,
    pub detail: SharedString,
}

/// The Recent row detail: "2h · agent 1", "yesterday", or "14 roots" folded into the name.
pub fn recent_row_detail(age: &str, agents: usize) -> SharedString {
    if agents == 0 {
        SharedString::from(age.to_string())
    } else {
        ui_text::text!("{age} · agent {agents}", age = age, agents = agents)
    }
}

/// The project switcher (⌃⌥P) drawn from plain data.
#[derive(IntoElement, Clone, Debug, PartialEq)]
pub struct ProjectSwitcherScene {
    pub open_now: Vec<SwitcherRow>,
    pub recent: Vec<SwitcherRow>,
    pub loading: bool,
}

impl ProjectSwitcherScene {
    fn row(name: &'static str, detail: SharedString) -> SwitcherRow {
        SwitcherRow {
            name: SharedString::new_static(name),
            detail,
        }
    }

    pub fn card() -> Self {
        Self {
            open_now: vec![
                Self::row("moon-core", ui_text::text!("this window")),
                Self::row("moon-docs", ui_text::text!("window {number}", number = 2)),
            ],
            recent: vec![
                Self::row("acme-platform", recent_row_detail("2h", 1)),
                Self::row("billing-service", recent_row_detail("yesterday", 0)),
                Self::row("client-work · 14 roots", recent_row_detail("3d", 0)),
            ],
            loading: false,
        }
    }

    pub fn loading() -> Self {
        Self {
            open_now: Vec::new(),
            recent: Vec::new(),
            loading: true,
        }
    }
}

impl RenderOnce for ProjectSwitcherScene {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let shortcuts = ["⌘O", "⇧⌘O", "", "⌥⌘O"];
        popover_surface(POPOVER_WIDTH, cx)
            .child(popover_search_field(
                ui_text::text!("Switch project"),
                Some(SharedString::new_static("⌃⌥P")),
                cx,
            ))
            .when(!self.open_now.is_empty(), |this| {
                this.child(popover_section_title(
                    project_switcher_section_title(ProjectSwitcherSection::OpenNow),
                    cx,
                ))
                .children(self.open_now.iter().enumerate().map(|(index, row)| {
                    popover_row(row.name.clone(), Some(row.detail.clone()), index == 0, cx)
                }))
            })
            .child(popover_section_title(
                project_switcher_section_title(ProjectSwitcherSection::Recent),
                cx,
            ))
            .when(self.loading, |this| this.child(SkeletonRows::new(4).flat()))
            .when(!self.loading, |this| {
                this.children(
                    self.recent.iter().map(|row| {
                        popover_row(row.name.clone(), Some(row.detail.clone()), false, cx)
                    }),
                )
                .child(popover_separator(cx))
                .children(
                    project_switcher_footer_labels()
                        .into_iter()
                        .zip(shortcuts)
                        .map(|(label, shortcut)| {
                            popover_row(
                                label,
                                (!shortcut.is_empty()).then(|| SharedString::new_static(shortcut)),
                                false,
                                cx,
                            )
                        }),
                )
            })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BranchRow {
    pub name: SharedString,
    pub detail: Option<SharedString>,
    pub current: bool,
}

/// "origin ⇣2", "2 ahead", "2 behind": the right detail of a branch row.
pub fn branch_row_detail(upstream: Option<&str>, ahead: u32, behind: u32) -> Option<SharedString> {
    match (upstream, ahead, behind) {
        (Some(remote), 0, behind) if behind > 0 => Some(ui_text::text!(
            "{remote} ⇣{behind}",
            remote = remote,
            behind = behind
        )),
        (_, ahead, 0) if ahead > 0 => Some(ui_text::text!("{ahead} ahead", ahead = ahead)),
        (_, 0, behind) if behind > 0 => Some(ui_text::text!("{behind} behind", behind = behind)),
        (_, ahead, behind) if ahead > 0 && behind > 0 => Some(ui_text::text!(
            "{ahead} ahead · {behind} behind",
            ahead = ahead,
            behind = behind
        )),
        _ => None,
    }
}

/// The branch picker drawn from plain data.
#[derive(IntoElement, Clone, Debug, PartialEq)]
pub struct BranchPickerScene {
    pub local: Vec<BranchRow>,
    pub remote: Vec<BranchRow>,
    pub highlighted: usize,
    pub create: Option<SharedString>,
}

impl BranchPickerScene {
    pub fn card() -> Self {
        let row = |name: &'static str, detail: Option<SharedString>, current: bool| BranchRow {
            name: SharedString::new_static(name),
            detail,
            current,
        };
        Self {
            local: vec![
                row("main", branch_row_detail(Some("origin"), 0, 2), true),
                row("feat/retry", branch_row_detail(None, 2, 0), false),
                row("fix/timeout", None, false),
            ],
            remote: vec![row("origin/release-0.42", None, false)],
            highlighted: 1,
            create: Some(SharedString::new_static("feat/retry-v2")),
        }
    }
}

impl RenderOnce for BranchPickerScene {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let highlighted = self.highlighted;
        let branch_label = |row: &BranchRow| {
            if row.current {
                SharedString::from(format!("✓ {}", row.name))
            } else {
                row.name.clone()
            }
        };
        popover_surface(POPOVER_WIDTH, cx)
            .child(popover_search_field(
                ui_text::text!("Switch branch or create one"),
                None,
                cx,
            ))
            .child(popover_section_title(ui_text::text!("Local"), cx))
            .children(self.local.iter().enumerate().map(|(index, row)| {
                popover_row(
                    branch_label(row),
                    row.detail.clone(),
                    index == highlighted,
                    cx,
                )
            }))
            .when(!self.remote.is_empty(), |this| {
                this.child(popover_section_title(ui_text::text!("Remote"), cx))
                    .children(self.remote.iter().enumerate().map(|(index, row)| {
                        popover_row(
                            branch_label(row),
                            row.detail.clone(),
                            self.local.len() + index == highlighted,
                            cx,
                        )
                    }))
            })
            .when_some(self.create, |this, name| {
                this.child(popover_separator(cx)).child(popover_row(
                    ui_text::text!("＋ Create branch “{name}”", name = name),
                    Some(SharedString::new_static("⌘↵")),
                    false,
                    cx,
                ))
            })
    }
}

/// The account menu, from what Moon knows about the person and the updater.
#[derive(IntoElement, Clone, Debug, PartialEq)]
pub struct AccountMenu {
    pub user: SharedString,
    pub version: SharedString,
    pub agents_needing_sign_in: usize,
    pub ready_update: Option<SharedString>,
}

impl AccountMenu {
    pub fn card() -> Self {
        Self {
            user: SharedString::new_static("Han"),
            version: SharedString::new_static("0.2.0"),
            agents_needing_sign_in: 1,
            ready_update: Some(SharedString::new_static("0.42")),
        }
    }

    pub fn header(&self) -> SharedString {
        ui_text::text!("Moon {version}", version = self.version)
    }

    pub fn sign_in_badge(&self) -> Option<SharedString> {
        (self.agents_needing_sign_in > 0)
            .then(|| SharedString::from(format!("▲ {}", self.agents_needing_sign_in)))
    }

    pub fn update_row(&self) -> Option<SharedString> {
        self.ready_update
            .as_ref()
            .map(|version| ui_text::text!("Moon {version} is ready · Restart", version = version))
    }
}

impl RenderOnce for AccountMenu {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let warning = cx.theme().status().warning;
        let accent_text = cx.theme().moon().accent_human_text;
        let header = h_flex()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.user.clone()),
            )
            .child(
                div()
                    .text_color(colors.text)
                    .child(SharedString::from(format!(" · {}", self.header()))),
            );
        let badge = self.sign_in_badge();
        popover_surface(ACCOUNT_MENU_WIDTH, cx)
            .child(popover_row(header, None, false, cx))
            .child(popover_separator(cx))
            .child(
                popover_row(ui_text::text!("Accounts & agents"), None, false, cx).when_some(
                    badge,
                    |this, badge| {
                        this.child(div().text_size(px(11.0)).text_color(warning).child(badge))
                    },
                ),
            )
            .child(popover_row(
                ui_text::text!("Settings"),
                Some(SharedString::new_static("⌘,")),
                false,
                cx,
            ))
            .child(popover_row(
                ui_text::text!("Keyboard shortcuts"),
                Some(SharedString::new_static("⌘K ⌘S")),
                false,
                cx,
            ))
            .child(popover_row(
                ui_text::text!("Check for updates…"),
                None,
                false,
                cx,
            ))
            .when_some(self.update_row(), |this, update| {
                this.child(popover_separator(cx))
                    .child(popover_row(update, None, false, cx).text_color(accent_text))
            })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LanguageServerState {
    Running,
    Error,
}

/// The language server popover opened from the status bar's language item.
#[derive(IntoElement, Clone, Debug, PartialEq)]
pub struct LanguageServerPopover {
    pub server: SharedString,
    pub version: Option<SharedString>,
    pub state: LanguageServerState,
}

impl LanguageServerPopover {
    pub fn card() -> Self {
        Self {
            server: SharedString::new_static("rust-analyzer"),
            version: Some(SharedString::new_static("2026-12-08")),
            state: LanguageServerState::Running,
        }
    }

    pub fn status_label(&self) -> SharedString {
        match self.state {
            LanguageServerState::Running => ui_text::text!("running"),
            LanguageServerState::Error => ui_text::text!("error"),
        }
    }

    /// The rows in order; a failed server leads with Restart and highlights it.
    pub fn rows(&self) -> Vec<(SharedString, bool)> {
        let restart_highlighted = self.state == LanguageServerState::Error;
        vec![
            (ui_text::text!("Restart server"), restart_highlighted),
            (ui_text::text!("Show output"), false),
            (ui_text::text!("Server settings…"), false),
        ]
    }

    fn status_color(&self, cx: &App) -> Hsla {
        match self.state {
            LanguageServerState::Running => cx.theme().status().success,
            LanguageServerState::Error => cx.theme().status().error,
        }
    }
}

impl RenderOnce for LanguageServerPopover {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let title = h_flex()
            .gap(px(4.0))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.server.clone()),
            )
            .when_some(self.version.clone(), |this, version| this.child(version));
        let status_color = self.status_color(cx);
        popover_surface(ACCOUNT_MENU_WIDTH, cx)
            .child(
                popover_row(title, None, false, cx).child(
                    div()
                        .text_size(px(11.0))
                        .text_color(status_color)
                        .child(self.status_label()),
                ),
            )
            .child(popover_separator(cx))
            .children(
                self.rows()
                    .into_iter()
                    .map(|(label, highlighted)| popover_row(label, None, highlighted, cx)),
            )
    }
}

/// The language mode picker opened from the status bar.
#[derive(IntoElement, Clone, Debug, PartialEq)]
pub struct LanguageModeScene {
    pub languages: Vec<SharedString>,
    pub current: usize,
}

impl LanguageModeScene {
    pub fn card() -> Self {
        Self {
            languages: vec![
                SharedString::new_static("Rust"),
                SharedString::new_static("Plain Text"),
                SharedString::new_static("TOML"),
            ],
            current: 0,
        }
    }
}

impl RenderOnce for LanguageModeScene {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let current = self.current;
        popover_surface(LANGUAGE_MODE_WIDTH, cx)
            .child(popover_search_field(
                ui_text::text!("Select language mode"),
                None,
                cx,
            ))
            .children(
                self.languages
                    .into_iter()
                    .enumerate()
                    .map(|(index, language)| {
                        let is_current = index == current;
                        popover_row(
                            language,
                            is_current.then(|| ui_text::text!("current")),
                            is_current,
                            cx,
                        )
                    }),
            )
            .child(popover_row(ui_text::text!("Auto detect"), None, false, cx))
    }
}

fn project_button_row() -> AnyElement {
    h_flex()
        .gap(px(18.0))
        .children(
            [
                ("project-button-rest", ProjectButtonState::Rest),
                ("project-button-hover", ProjectButtonState::Hover),
                ("project-button-open", ProjectButtonState::Open),
            ]
            .into_iter()
            .map(|(id, state)| ProjectButton::new(id, "moon-core").state(state)),
        )
        .into_any_element()
}

pub fn title_controls_cell(id: &str, _window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let element = match id {
        "project-button" => project_button_row(),
        "project-switcher" => ProjectSwitcherScene::card().into_any_element(),
        "project-switcher-loading" => ProjectSwitcherScene::loading().into_any_element(),
        "branch-picker" => BranchPickerScene::card().into_any_element(),
        "branch-switch-changes" => div()
            .w(POPOVER_WIDTH)
            .font_ui(cx)
            .child(git_ui_core::branch_switch_notice::branch_switch_notice(
                4, None,
            ))
            .into_any_element(),
        "account-menu" => AccountMenu::card().into_any_element(),
        "language-server" => LanguageServerPopover::card().into_any_element(),
        "language-mode" => LanguageModeScene::card().into_any_element(),
        _ => return None,
    };
    Some(
        div()
            .p(px(12.0))
            .bg(cx.theme().moon().surface_sunken)
            .size_full()
            .child(element)
            .into_any_element(),
    )
}

pub fn project_button_tooltip(_window: &mut Window, cx: &mut App) -> gpui::AnyView {
    Tooltip::for_action(
        ui_text::text!("Switch project"),
        &crate::ToggleProjectMenu,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_are_unique_and_known() {
        let mut ids: Vec<_> = TITLE_CONTROLS_CELLS.iter().map(|(id, _, _)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), TITLE_CONTROLS_CELLS.len());
    }

    #[test]
    fn recent_detail_mentions_agents_only_when_present() {
        assert_eq!(recent_row_detail("2h", 1).as_ref(), "2h · agent 1");
        assert_eq!(recent_row_detail("yesterday", 0).as_ref(), "yesterday");
    }

    #[test]
    fn branch_detail_follows_the_card() {
        assert_eq!(
            branch_row_detail(Some("origin"), 0, 2).as_deref(),
            Some("origin ⇣2")
        );
        assert_eq!(branch_row_detail(None, 2, 0).as_deref(), Some("2 ahead"));
        assert_eq!(branch_row_detail(Some("origin"), 0, 0), None);
        assert_eq!(
            branch_row_detail(Some("origin"), 1, 3).as_deref(),
            Some("1 ahead · 3 behind")
        );
    }

    #[test]
    fn account_menu_badge_and_update_row() {
        let menu = AccountMenu::card();
        assert_eq!(menu.header().as_ref(), "Moon 0.2.0");
        assert_eq!(menu.sign_in_badge().as_deref(), Some("▲ 1"));
        assert_eq!(
            menu.update_row().as_deref(),
            Some("Moon 0.42 is ready · Restart")
        );
        let quiet = AccountMenu {
            agents_needing_sign_in: 0,
            ready_update: None,
            ..AccountMenu::card()
        };
        assert_eq!(quiet.sign_in_badge(), None);
        assert_eq!(quiet.update_row(), None);
    }

    #[test]
    fn failed_server_highlights_restart_first() {
        let running = LanguageServerPopover::card();
        assert_eq!(running.status_label().as_ref(), "running");
        assert!(running.rows().iter().all(|(_, highlighted)| !highlighted));
        let failed = LanguageServerPopover {
            state: LanguageServerState::Error,
            ..LanguageServerPopover::card()
        };
        let rows = failed.rows();
        assert_eq!(rows[0].0.as_ref(), "Restart server");
        assert!(rows[0].1);
    }

    #[test]
    fn skeleton_waits_400ms() {
        assert!(!recent_projects::show_recent_skeleton(
            false,
            Duration::from_millis(399)
        ));
        assert!(recent_projects::show_recent_skeleton(
            false,
            Duration::from_millis(400)
        ));
        assert!(!recent_projects::show_recent_skeleton(
            true,
            Duration::from_secs(5)
        ));
    }
}
