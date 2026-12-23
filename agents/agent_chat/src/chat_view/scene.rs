use std::rc::Rc;

use agent_spi::AgentMode;
use gpui::{
    AnyElement, App, BoxShadow, ElementId, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement, RenderOnce, Role, SharedString, StatefulInteractiveElement as _, Styled, Window,
    div, point, px,
};
use theme::ActiveTheme as _;
use ui::{
    DisplaySize, DisplayText, IconName, Kbd, StatusGlyph, StatusGlyphKind, UsageRing, h_flex,
    prelude::*, v_flex,
};

use super::code_font;
use crate::chat_style::{agent_loader, icon, tracked_upper};

pub type SceneHandler = Rc<dyn Fn(&mut Window, &mut App)>;

pub const RADIUS_MD: f32 = 6.;
pub const RADIUS_LG: f32 = 10.;
pub const COMPOSER_BAR_HEIGHT: f32 = 28.;
pub const SEND_BUTTON_SIZE: f32 = 28.;
pub const TOOL_LINE_HEIGHT: f32 = 28.;
pub const APPROVAL_INDENT: f32 = 22.;
pub const CHANGES_VISIBLE_FILES: usize = 5;
pub const EMPTY_STATE_MAX_WIDTH: f32 = 368.;
const ONE_LINE_LABEL_CHARS: usize = 120;

pub const EMPTY_TITLE: &str = "No satellites yet.";
pub const SUGGESTIONS: [&str; 3] = [
    "Explain the architecture of src/",
    "Find and fix failing tests",
    "Write a README for this repo",
];

pub fn empty_description(project_name: &str, agent_name: &str) -> SharedString {
    if project_name.trim().is_empty() {
        ui_text::text!(
            "Ask anything about this project. {agent} can read, edit and run commands. You review every change.",
            agent = agent_name
        )
    } else {
        ui_text::text!(
            "Ask anything about {project}. {agent} can read, edit and run commands. You review every change.",
            project = project_name,
            agent = agent_name
        )
    }
}

/// 07 §1.5: the send button is lit only when there is something to send.
pub fn send_enabled(
    text: &str,
    attachment_count: usize,
    context_count: usize,
    staging_count: usize,
) -> bool {
    staging_count == 0 && (!text.trim().is_empty() || attachment_count > 0 || context_count > 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerState {
    Ready,
    /// An old chat opened from the history.
    Reading,
    SessionEnded,
    NeedsSignIn,
    NotInstalled,
}

pub fn composer_placeholder(state: ComposerState, agent_name: &str) -> SharedString {
    match state {
        ComposerState::Ready => ui_text::text!(
            "Ask {agent}. @ to add context, / for commands",
            agent = agent_name
        ),
        ComposerState::Reading => ui_text::text!("Continue this chat"),
        ComposerState::SessionEnded => ui_text::text!("Session ended. Resume to continue."),
        ComposerState::NeedsSignIn => {
            ui_text::text!("Sign in to {agent} to start a session", agent = agent_name)
        }
        ComposerState::NotInstalled => {
            ui_text::text!("Install {agent} to start a session", agent = agent_name)
        }
    }
}

pub const AGENT_MODES: [AgentMode; 3] = [AgentMode::Ask, AgentMode::Edit, AgentMode::Agent];

pub fn mode_label(mode: AgentMode) -> &'static str {
    match mode {
        AgentMode::Ask => "Ask",
        AgentMode::Edit => "Edit",
        AgentMode::Agent => "Agent",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalChoice {
    AllowOnce,
    AlwaysAllow,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneButtonStyle {
    Human,
    Agent,
    Secondary,
    Ghost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalButton {
    pub choice: ApprovalChoice,
    pub label: SharedString,
    pub keycap: Option<&'static str>,
    pub style: SceneButtonStyle,
    pub enabled: bool,
}

/// "Always allow" is offered for commands only, because only a command can be remembered.
pub fn approval_buttons(command: Option<&str>, always_enabled: bool) -> Vec<ApprovalButton> {
    let mut buttons = vec![ApprovalButton {
        choice: ApprovalChoice::AllowOnce,
        label: ui_text::text!("Allow once"),
        keycap: Some("⌘↵"),
        style: SceneButtonStyle::Human,
        enabled: true,
    }];
    if let Some(command) = command {
        buttons.push(ApprovalButton {
            choice: ApprovalChoice::AlwaysAllow,
            label: ui_text::text!(
                "Always allow \"{command}\"",
                command = one_line_label("", command)
            ),
            keycap: None,
            style: SceneButtonStyle::Secondary,
            enabled: always_enabled,
        });
    }
    buttons.push(ApprovalButton {
        choice: ApprovalChoice::Deny,
        label: ui_text::text!("Deny"),
        keycap: Some("⌘⇧⌫"),
        style: SceneButtonStyle::Ghost,
        enabled: true,
    });
    buttons
}

/// ⌘↵ in the composer sends when there is a draft, and answers the pending request otherwise.
pub fn approval_for_send_shortcut(
    approval_pending: bool,
    composer_has_content: bool,
) -> Option<ApprovalChoice> {
    (approval_pending && !composer_has_content).then_some(ApprovalChoice::AllowOnce)
}

pub fn one_line_label(verb: &str, target: &str) -> String {
    let mut lines = target
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default();
    let has_more = lines.next().is_some();
    let mut flattened: String = first.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated = flattened.chars().count() > ONE_LINE_LABEL_CHARS;
    if truncated {
        flattened = flattened.chars().take(ONE_LINE_LABEL_CHARS).collect();
    }
    if has_more || truncated {
        flattened.push('…');
    }
    match (verb.trim().is_empty(), flattened.is_empty()) {
        (true, _) => flattened,
        (false, true) => verb.trim().to_string(),
        (false, false) => format!("{} {flattened}", verb.trim()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: SharedString,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangesSummary {
    pub files: Vec<ChangedFile>,
}

impl ChangesSummary {
    /// Merges per-hunk stats into one row per file, keeping first-seen order.
    pub fn from_hunks(hunks: impl IntoIterator<Item = (SharedString, u32, u32)>) -> Self {
        let mut files: Vec<ChangedFile> = Vec::new();
        for (path, additions, deletions) in hunks {
            match files.iter_mut().find(|file| file.path == path) {
                Some(file) => {
                    file.additions = file.additions.saturating_add(additions);
                    file.deletions = file.deletions.saturating_add(deletions);
                }
                None => files.push(ChangedFile {
                    path,
                    additions,
                    deletions,
                }),
            }
        }
        Self { files }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn additions(&self) -> u32 {
        self.files
            .iter()
            .fold(0, |total, file| total.saturating_add(file.additions))
    }

    pub fn deletions(&self) -> u32 {
        self.files
            .iter()
            .fold(0, |total, file| total.saturating_add(file.deletions))
    }

    pub fn files_label(&self) -> SharedString {
        match self.files.len() {
            1 => ui_text::text!("1 file"),
            count => ui_text::text!("{count} files", count = count),
        }
    }

    pub fn hidden_files(&self) -> usize {
        self.files.len().saturating_sub(CHANGES_VISIBLE_FILES)
    }
}

fn tertiary(cx: &App) -> Hsla {
    cx.theme().colors().text_placeholder
}

fn diff_stats(additions: u32, deletions: u32, cx: &App) -> impl IntoElement {
    let status = cx.theme().status();
    h_flex()
        .flex_none()
        .gap(px(6.))
        .font(code_font(cx))
        .text_size(px(12.))
        .when(additions > 0, |this| {
            this.child(
                div()
                    .text_color(status.success)
                    .child(format!("+{additions}")),
            )
        })
        .when(deletions > 0, |this| {
            this.child(
                div()
                    .text_color(status.error)
                    .child(format!("−{deletions}")),
            )
        })
}

/// Small (24px) Moon button with an optional literal keycap, as in the Orbit card's `.m-btn.sm`.
#[derive(IntoElement)]
pub struct SceneButton {
    id: ElementId,
    label: SharedString,
    keycap: Option<SharedString>,
    boxed_keycap: bool,
    style: SceneButtonStyle,
    enabled: bool,
    tooltip: Option<SharedString>,
    on_click: Option<SceneHandler>,
}

impl SceneButton {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        style: SceneButtonStyle,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            keycap: None,
            boxed_keycap: false,
            style,
            enabled: true,
            tooltip: None,
            on_click: None,
        }
    }

    pub fn keycap(mut self, keycap: impl Into<SharedString>) -> Self {
        self.keycap = Some(keycap.into());
        self
    }

    pub fn boxed_keycap(mut self, keycap: impl Into<SharedString>) -> Self {
        self.keycap = Some(keycap.into());
        self.boxed_keycap = true;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn on_click(mut self, handler: Option<SceneHandler>) -> Self {
        self.on_click = handler;
        self
    }
}

impl RenderOnce for SceneButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();
        let (background, hover_background, foreground, bordered) = match self.style {
            SceneButtonStyle::Human => (
                moon.accent_human,
                moon.accent_human_hover,
                moon.text_on_accent,
                false,
            ),
            SceneButtonStyle::Agent => (
                moon.accent_agent,
                moon.accent_agent_hover,
                moon.text_on_agent,
                false,
            ),
            SceneButtonStyle::Secondary => (
                colors.element_background,
                colors.element_hover,
                colors.text,
                true,
            ),
            SceneButtonStyle::Ghost => (
                gpui::transparent_black(),
                colors.ghost_element_hover,
                colors.text_muted,
                false,
            ),
        };
        let (background, foreground) = if self.enabled {
            (background, foreground)
        } else {
            (colors.element_disabled, colors.text_disabled)
        };
        let border_color = colors.border;
        let enabled = self.enabled;
        let mut accessible_label = self.label.to_string();
        if let Some(keycap) = &self.keycap {
            accessible_label.push(' ');
            accessible_label.push_str(keycap);
        }
        h_flex()
            .id(self.id)
            .role(Role::Button)
            .aria_label(accessible_label)
            .flex_none()
            .h(px(24.))
            .px(px(10.))
            .gap(px(6.))
            .rounded(px(RADIUS_MD))
            .bg(background)
            .when(bordered && enabled, |this| {
                this.border_1().border_color(border_color)
            })
            .text_size(px(12.))
            .line_height(px(20.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(foreground)
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(move |style| style.bg(hover_background))
            })
            .child(self.label)
            .when_some(self.keycap, |this, keycap| {
                if self.boxed_keycap {
                    this.child(Kbd::new(keycap))
                } else {
                    this.child(
                        div()
                            .font(code_font(cx))
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .opacity(0.75)
                            .child(keycap),
                    )
                }
            })
            .when_some(self.tooltip, |this, tooltip| {
                this.tooltip(ui::Tooltip::text(tooltip))
            })
            .when_some(self.on_click.filter(|_| enabled), |this, handler| {
                this.on_click(move |_, window, cx| handler(window, cx))
            })
    }
}

/// The 64×40 orbit drawing above the empty title: two orbits, one Harvest satellite, two stars.
pub fn orbit_illustration(cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let star = colors.text_placeholder;
    let star_at = |left: f32, top: f32| {
        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .size(px(2.))
            .rounded_full()
            .bg(star)
    };
    div()
        .relative()
        .flex_none()
        .w(px(64.))
        .h(px(40.))
        .child(
            div()
                .absolute()
                .left(px(16.))
                .top(px(6.))
                .size(px(32.))
                .rounded_full()
                .border_1()
                .border_color(colors.border_variant),
        )
        .child(
            div()
                .absolute()
                .left(px(23.))
                .top(px(13.))
                .size(px(18.))
                .rounded_full()
                .border_1()
                .border_dashed()
                .border_color(colors.border),
        )
        .child(
            div()
                .absolute()
                .left(px(43.5))
                .top(px(11.5))
                .size(px(5.))
                .rounded_full()
                .bg(cx.theme().moon().accent_agent),
        )
        .child(star_at(11., 7.))
        .child(star_at(53., 31.))
}

pub type SuggestionHandler = Rc<dyn Fn(&'static str, &mut Window, &mut App)>;

/// Orbit card, cell 1: empty transcript with the orbit drawing and three starters.
#[derive(IntoElement)]
pub struct OrbitEmptyState {
    project_name: SharedString,
    agent_name: SharedString,
    on_suggestion: Option<SuggestionHandler>,
}

impl OrbitEmptyState {
    pub fn new(project_name: impl Into<SharedString>, agent_name: impl Into<SharedString>) -> Self {
        Self {
            project_name: project_name.into(),
            agent_name: agent_name.into(),
            on_suggestion: None,
        }
    }

    pub fn on_suggestion(mut self, handler: SuggestionHandler) -> Self {
        self.on_suggestion = Some(handler);
        self
    }
}

impl RenderOnce for OrbitEmptyState {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();
        let title = ui_text::lookup_key("empty.orbit.sessions.title", EMPTY_TITLE);
        let hover_background = colors.element_hover;
        let hover_text = colors.text;
        let on_suggestion = self.on_suggestion;
        v_flex()
            .w_full()
            .max_w(px(EMPTY_STATE_MAX_WIDTH))
            .mx_auto()
            .items_center()
            .gap(px(8.))
            .px(px(16.))
            .child(orbit_illustration(cx))
            .child(DisplayText::new(title).size(DisplaySize::Medium))
            .child(
                div()
                    .max_w(px(300.))
                    .text_center()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(colors.text_muted)
                    .child(empty_description(&self.project_name, &self.agent_name)),
            )
            .child(
                v_flex().w_full().mt(px(8.)).gap(px(6.)).children(
                    SUGGESTIONS
                        .into_iter()
                        .enumerate()
                        .map(move |(index, suggestion)| {
                            let handler = on_suggestion.clone();
                            h_flex()
                                .id(("orbit-suggestion", index))
                                .role(Role::Button)
                                .aria_label(suggestion)
                                .h(px(28.))
                                .px(px(10.))
                                .rounded(px(RADIUS_MD))
                                .bg(moon.surface_panel)
                                .border_1()
                                .border_color(colors.border_variant)
                                .text_size(px(12.))
                                .text_color(colors.text_muted)
                                .child(div().min_w_0().truncate().child(suggestion))
                                .when_some(handler, |this, handler| {
                                    this.cursor_pointer()
                                        .hover(move |style| {
                                            style.bg(hover_background).text_color(hover_text)
                                        })
                                        .on_click(move |_, window, cx| {
                                            handler(suggestion, window, cx)
                                        })
                                })
                        }),
                ),
            )
    }
}

/// The composer card: elevated surface, large radius, Selene ring and glow while focused.
pub fn composer_frame(focused: bool, cx: &App) -> gpui::Div {
    let moon = cx.theme().moon();
    let ring = |color: Hsla, spread: f32| BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(spread),
        inset: false,
    };
    div()
        .w_full()
        .rounded(px(RADIUS_LG))
        .bg(moon.surface_elevated)
        .flex()
        .flex_col()
        .when(focused, |this| {
            this.shadow(vec![ring(moon.focus_glow, 4.), ring(moon.accent_human, 1.)])
        })
}

pub type ModeHandler = Rc<dyn Fn(AgentMode, &mut Window, &mut App)>;

/// Ask / Edit / Agent segmented control that lives in the composer bar.
pub fn mode_segment(
    selected: AgentMode,
    on_select: Option<ModeHandler>,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let selected_background = colors.element_hover;
    let selected_text = colors.text;
    let rest_text = tertiary(cx);
    h_flex()
        .id("orbit-composer-mode")
        .role(Role::RadioGroup)
        .aria_label(ui_text::text!("Agent mode"))
        .flex_none()
        .p(px(2.))
        .rounded(px(RADIUS_MD))
        .bg(moon.surface_sunken)
        .text_size(px(11.))
        .line_height(px(18.))
        .children(AGENT_MODES.into_iter().map(move |mode| {
            let active = mode == selected;
            let label = mode_label(mode);
            let handler = on_select.clone();
            div()
                .id(SharedString::from(format!("orbit-composer-mode-{label}")))
                .role(Role::RadioButton)
                .aria_label(label)
                .px(px(8.))
                .py(px(1.))
                .rounded(px(4.))
                .text_color(if active { selected_text } else { rest_text })
                .when(active, |this| this.bg(selected_background))
                .child(label)
                .when_some(handler, |this, handler| {
                    this.cursor_pointer()
                        .when(!active, |this| {
                            this.hover(move |style| style.text_color(selected_text))
                        })
                        .on_click(move |_, window, cx| handler(mode, window, cx))
                })
        }))
}

/// 28px round send button: a ghost ring while there is nothing to send, Selene once there is.
pub fn send_button(lit: bool, cx: &App) -> gpui::Stateful<gpui::Div> {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let glyph_color = if lit {
        moon.text_on_accent
    } else {
        colors.text_disabled
    };
    div()
        .id("agent-send")
        .role(Role::Button)
        .size(px(SEND_BUTTON_SIZE))
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .map(|this| {
            if lit {
                this.bg(moon.accent_human)
            } else {
                this.border_1().border_color(colors.border)
            }
        })
        .child(icon(IconName::AgentSend, px(14.), glyph_color))
}

pub fn bar_glyph(id: &'static str, icon_name: IconName, cx: &App) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .size(px(20.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .child(icon(icon_name, px(14.), tertiary(cx)))
}

/// "Agent ▾", for a composer too narrow for the segments.
pub fn mode_label_menu(mode: AgentMode, cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    composer_menu_label(mode_label(mode).into(), colors.text)
}

fn composer_menu_label(label: SharedString, color: Hsla) -> gpui::Div {
    h_flex()
        .flex_none()
        .h(px(24.))
        .px(px(6.))
        .gap(px(4.))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(label)
        .child(icon(IconName::AgentArrowDown, px(12.), color))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeTone {
    Warning,
    Danger,
}

/// One line above the composer that names what is running out, with a way forward.
pub fn composer_notice(
    tone: NoticeTone,
    text: SharedString,
    detail: Option<SharedString>,
    action: SceneButton,
    cx: &App,
) -> gpui::Div {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let (glyph, color, background) = match tone {
        NoticeTone::Warning => (
            StatusGlyphKind::WarningTriangle,
            status.warning,
            status.warning_background,
        ),
        NoticeTone::Danger => (
            StatusGlyphKind::Error,
            status.error,
            status.error_background,
        ),
    };
    h_flex()
        .mb(px(8.))
        .w_full()
        .min_h(px(36.))
        .py(px(4.))
        .pl(px(10.))
        .pr(px(6.))
        .gap(px(8.))
        .rounded(px(RADIUS_MD))
        .bg(background)
        .text_size(px(12.))
        .text_color(colors.text)
        .child(StatusGlyph::new(glyph).size(px(12.)).color(color))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .flex_wrap()
                .gap_x(px(4.))
                .child(text)
                .children(detail.map(|detail| div().text_color(colors.text_muted).child(detail))),
        )
        .child(action)
}

pub fn composer_bar(
    leading: impl IntoIterator<Item = AnyElement>,
    trailing: impl IntoIterator<Item = AnyElement>,
    cx: &App,
) -> gpui::Div {
    h_flex()
        .flex_none()
        .h(px(COMPOSER_BAR_HEIGHT))
        .gap(px(10.))
        .text_size(px(12.))
        .text_color(tertiary(cx))
        .child(h_flex().flex_1().min_w_0().gap(px(10.)).children(leading))
        .children(trailing)
}

/// Static composer for goldens. The live composer swaps the text line for the editor.
#[derive(IntoElement)]
pub struct ComposerScene {
    pub draft: Option<SharedString>,
    pub placeholder: SharedString,
    pub model: SharedString,
    pub mode: AgentMode,
    /// Context used so far; `None` before the first message.
    pub context: Option<f32>,
    pub focused: bool,
}

impl RenderOnce for ComposerScene {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let lit = self
            .draft
            .as_ref()
            .is_some_and(|draft| send_enabled(draft, 0, 0, 0));
        let line = match self.draft {
            Some(draft) => div().text_color(colors.text).child(draft),
            None => div().text_color(tertiary(cx)).child(self.placeholder),
        };
        div().w_full().px(px(12.)).pt(px(8.)).pb(px(12.)).child(
            composer_frame(self.focused, cx)
                .px(px(12.))
                .py(px(10.))
                .child(line.flex_1().text_size(px(13.)).line_height(px(20.)))
                .child(composer_bar(
                    [
                        bar_glyph("agent-attach", IconName::Plus, cx).into_any_element(),
                        div().flex_1().into_any_element(),
                        composer_menu_label(self.model, colors.text_muted).into_any_element(),
                    ],
                    [mode_label_menu(self.mode, cx).into_any_element()]
                        .into_iter()
                        .chain(
                            self.context
                                .map(|fraction| UsageRing::new(fraction).into_any_element()),
                        )
                        .chain([send_button(lit, cx).into_any_element()]),
                    cx,
                )),
        )
    }
}

/// "YOU" above a message from the person.
pub fn who_you(cx: &App) -> impl IntoElement {
    div()
        .mb(px(2.))
        .text_size(px(10.))
        .line_height(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(tertiary(cx))
        .child(tracked_upper(&ui_text::text!("You")))
}

/// The agent's name in Harvest above its messages, with its 12px provider glyph.
pub fn who_agent(name: &str, logo: Option<IconName>, cx: &App) -> impl IntoElement {
    let color = cx.theme().moon().accent_agent_text;
    h_flex()
        .mb(px(2.))
        .gap(px(4.))
        .text_size(px(10.))
        .line_height(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .children(logo.map(|logo| icon(logo, px(12.), color)))
        .child(tracked_upper(name))
}

/// A message from the person: Selene bar on the left, no bubble.
pub fn user_message_frame(cx: &App) -> gpui::Div {
    v_flex()
        .min_w_0()
        .border_l_2()
        .border_color(cx.theme().moon().accent_human)
        .pl(px(10.))
        .child(who_you(cx))
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolLineStatus {
    Done,
    Failed,
    Running,
    Pending,
}

/// One tool call collapsed to a single 28px line.
#[derive(IntoElement)]
pub struct ToolLine {
    id: ElementId,
    icon_name: IconName,
    verb: SharedString,
    target: Option<SharedString>,
    stats: Option<(u32, u32)>,
    status: ToolLineStatus,
    meta: Option<SharedString>,
    expanded: bool,
    static_phase: Option<f32>,
    on_click: Option<SceneHandler>,
}

impl ToolLine {
    pub fn new(
        id: impl Into<ElementId>,
        icon_name: IconName,
        verb: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            icon_name,
            verb: verb.into(),
            target: None,
            stats: None,
            status: ToolLineStatus::Done,
            meta: None,
            expanded: false,
            static_phase: None,
            on_click: None,
        }
    }

    pub fn target(mut self, target: impl Into<SharedString>) -> Self {
        let target: SharedString = target.into();
        self.target =
            (!target.trim().is_empty()).then(|| SharedString::from(one_line_label("", &target)));
        self
    }

    pub fn on_click(mut self, handler: SceneHandler) -> Self {
        self.on_click = Some(handler);
        self
    }

    pub fn stats(mut self, stats: Option<(u32, u32)>) -> Self {
        self.stats = stats;
        self
    }

    pub fn status(mut self, status: ToolLineStatus) -> Self {
        self.status = status;
        self
    }

    /// Right-aligned duration or elapsed time, such as `0.4s` or `0:42`.
    pub fn meta(mut self, meta: impl Into<SharedString>) -> Self {
        self.meta = Some(meta.into());
        self
    }

    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = expanded;
        self
    }

    pub fn static_phase(mut self, phase: f32) -> Self {
        self.static_phase = Some(phase);
        self
    }

    pub fn accessible_label(&self) -> String {
        let label = one_line_label(&self.verb, self.target.as_deref().unwrap_or_default());
        match self.status {
            ToolLineStatus::Failed => format!("{label}, failed"),
            ToolLineStatus::Running => format!("{label}, running"),
            ToolLineStatus::Done | ToolLineStatus::Pending => label,
        }
    }
}

impl RenderOnce for ToolLine {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();
        let status = cx.theme().status();
        let failed = self.status == ToolLineStatus::Failed;
        let running = self.status == ToolLineStatus::Running;
        let accessible_label = self.accessible_label();
        let leading: AnyElement = if running {
            let mut loader = agent_loader((self.id.clone(), "phase"), 12.);
            if let Some(phase) = self.static_phase {
                loader = loader.phase_override(phase);
            }
            loader.into_any_element()
        } else {
            icon(
                self.icon_name,
                px(14.),
                if failed { status.error } else { tertiary(cx) },
            )
            .into_any_element()
        };
        let status_glyph = match self.status {
            ToolLineStatus::Done => Some(icon(IconName::AgentCheck, px(11.), tertiary(cx))),
            ToolLineStatus::Failed => Some(icon(IconName::AgentClose, px(11.), status.error)),
            ToolLineStatus::Running | ToolLineStatus::Pending => None,
        };
        h_flex()
            .id(self.id)
            .role(Role::Button)
            .aria_label(accessible_label)
            .aria_expanded(self.expanded)
            .w_full()
            .min_w_0()
            .min_h(px(TOOL_LINE_HEIGHT))
            .px(px(8.))
            .gap(px(8.))
            .rounded(px(RADIUS_MD))
            .bg(moon.surface_panel)
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(if failed {
                status.error
            } else {
                colors.text_muted
            })
            .child(icon(
                if self.expanded {
                    IconName::AgentArrowDown
                } else {
                    IconName::AgentArrowRight
                },
                px(10.),
                colors.text_disabled,
            ))
            .child(
                div()
                    .w(px(14.))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .child(leading),
            )
            .child(div().flex_none().child(self.verb))
            .when_some(self.target, |this, target| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font(code_font(cx))
                        .text_color(if failed { status.error } else { colors.text })
                        .child(target),
                )
            })
            .when_some(self.stats, |this, (additions, deletions)| {
                this.child(diff_stats(additions, deletions, cx))
            })
            .child(
                h_flex()
                    .ml_auto()
                    .flex_none()
                    .gap(px(6.))
                    .font(code_font(cx))
                    .text_size(px(11.))
                    .text_color(tertiary(cx))
                    .children(status_glyph)
                    .children(self.meta),
            )
            .when_some(self.on_click, |this, handler| {
                let hover_background = colors.element_hover;
                this.cursor_pointer()
                    .tab_index(0)
                    .hover(move |style| style.bg(hover_background))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        handler(window, cx)
                    })
            })
    }
}

/// An approval request, always expanded: Harvest frame, the command in a sunken well, and the
/// person's decision buttons (Allow once is Selene because the person decides).
#[derive(IntoElement)]
pub struct ApprovalRow {
    id: ElementId,
    icon_name: IconName,
    verb: SharedString,
    target: Option<SharedString>,
    detail: Option<AnyElement>,
    reasons: Vec<(SharedString, bool)>,
    buttons: Vec<ApprovalButton>,
    disabled_reason: Option<SharedString>,
    on_choice: Option<Rc<dyn Fn(ApprovalChoice, &mut Window, &mut App)>>,
}

impl ApprovalRow {
    pub fn new(
        id: impl Into<ElementId>,
        icon_name: IconName,
        verb: impl Into<SharedString>,
        buttons: Vec<ApprovalButton>,
    ) -> Self {
        Self {
            id: id.into(),
            icon_name,
            verb: verb.into(),
            target: None,
            detail: None,
            reasons: Vec::new(),
            buttons,
            disabled_reason: None,
            on_choice: None,
        }
    }

    pub fn target(mut self, target: impl Into<SharedString>) -> Self {
        let target: SharedString = target.into();
        self.target =
            (!target.trim().is_empty()).then(|| SharedString::from(one_line_label("", &target)));
        self
    }

    /// The full request, shown in the sunken well under the title line.
    pub fn detail(mut self, detail: impl IntoElement) -> Self {
        self.detail = Some(detail.into_any_element());
        self
    }

    /// Why Moon asks, one line for each. A warning gets a ▲ and stronger text.
    pub fn reasons(mut self, reasons: Vec<(SharedString, bool)>) -> Self {
        self.reasons = reasons;
        self
    }

    pub fn disabled_reason(mut self, reason: impl Into<SharedString>) -> Self {
        self.disabled_reason = Some(reason.into());
        self
    }

    pub fn on_choice(
        mut self,
        handler: impl Fn(ApprovalChoice, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_choice = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for ApprovalRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();
        let needs_you = ui_text::lookup_key("agent.state.needs_you", "Needs you");
        let accessible_label = format!(
            "{}: {}",
            needs_you,
            one_line_label(&self.verb, self.target.as_deref().unwrap_or_default())
        );
        let on_choice = self.on_choice;
        let disabled_reason = self.disabled_reason;
        let row_id = self.id.clone();
        let buttons = self.buttons.into_iter().map(move |button| {
            let choice = button.choice;
            let handler = on_choice.clone().map(|handler| -> SceneHandler {
                Rc::new(move |window, cx| handler(choice, window, cx))
            });
            let key = match choice {
                ApprovalChoice::AllowOnce => "allow-once",
                ApprovalChoice::AlwaysAllow => "allow-always",
                ApprovalChoice::Deny => "deny",
            };
            let mut scene_button =
                SceneButton::new((row_id.clone(), key), button.label, button.style)
                    .enabled(button.enabled)
                    .on_click(handler);
            if let Some(keycap) = button.keycap {
                scene_button = scene_button.keycap(keycap);
            }
            if !button.enabled
                && let Some(reason) = disabled_reason.clone()
            {
                scene_button = scene_button.tooltip(reason);
            }
            scene_button
        });
        h_flex()
            .id(self.id)
            .role(Role::Alert)
            .aria_label(accessible_label)
            .w_full()
            .min_w_0()
            .items_stretch()
            .rounded(px(RADIUS_MD))
            .overflow_hidden()
            .bg(moon.accent_agent_subtle)
            .child(div().flex_none().w(px(2.)).bg(moon.accent_agent))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .pl(px(6.))
                    .pr(px(8.))
                    .pt(px(6.))
                    .pb(px(10.))
                    .text_size(px(12.))
                    .text_color(colors.text_muted)
                    .child(
                        h_flex()
                            .h(px(22.))
                            .min_w_0()
                            .gap(px(8.))
                            .child(icon(
                                IconName::AgentArrowDown,
                                px(10.),
                                colors.text_disabled,
                            ))
                            .child(
                                div()
                                    .w(px(14.))
                                    .flex_none()
                                    .flex()
                                    .justify_center()
                                    .child(icon(self.icon_name, px(14.), tertiary(cx))),
                            )
                            .child(div().flex_none().child(self.verb))
                            .when_some(self.target, |this, target| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font(code_font(cx))
                                        .text_color(colors.text)
                                        .child(target),
                                )
                            })
                            .child(
                                h_flex()
                                    .ml_auto()
                                    .flex_none()
                                    .gap(px(6.))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(moon.accent_agent_text)
                                    .child(div().size(px(6.)).rounded_full().bg(moon.accent_agent))
                                    .child(needs_you),
                            ),
                    )
                    .when_some(self.detail, |this, detail| {
                        this.child(
                            div()
                                .ml(px(APPROVAL_INDENT))
                                .mt(px(6.))
                                .mb(px(8.))
                                .min_w_0()
                                .rounded(px(RADIUS_MD))
                                .bg(moon.surface_sunken)
                                .px(px(10.))
                                .py(px(6.))
                                .font(code_font(cx))
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(colors.text_muted)
                                .child(detail),
                        )
                    })
                    .children(self.reasons.into_iter().map(|(reason, warning)| {
                        h_flex()
                            .ml(px(APPROVAL_INDENT))
                            .mb(px(8.))
                            .min_w_0()
                            .items_start()
                            .gap(px(6.))
                            .line_height(px(18.))
                            .when(warning, |this| {
                                this.font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.text)
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(cx.theme().status().warning)
                                            .child("▲"),
                                    )
                            })
                            .child(div().flex_1().min_w_0().child(reason))
                    }))
                    .child(
                        h_flex()
                            .ml(px(APPROVAL_INDENT))
                            .flex_wrap()
                            .gap(px(6.))
                            .children(buttons),
                    ),
            )
    }
}

/// "Changes": what the agent wrote and has not been reviewed yet, with the way into Review.
#[derive(IntoElement)]
pub struct ChangesCard {
    summary: ChangesSummary,
    on_review: Option<SceneHandler>,
}

impl ChangesCard {
    pub fn new(summary: ChangesSummary) -> Self {
        Self {
            summary,
            on_review: None,
        }
    }

    pub fn on_review(mut self, handler: SceneHandler) -> Self {
        self.on_review = Some(handler);
        self
    }
}

impl RenderOnce for ChangesCard {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();
        let summary = self.summary;
        let hidden = summary.hidden_files();
        let file_rows = summary
            .files
            .iter()
            .take(CHANGES_VISIBLE_FILES)
            .map(|file| {
                h_flex()
                    .h(px(20.))
                    .min_w_0()
                    .gap(px(8.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font(code_font(cx))
                            .text_color(colors.text_muted)
                            .child(file.path.clone()),
                    )
                    .child(diff_stats(file.additions, file.deletions, cx))
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        v_flex()
            .id("orbit-changes")
            .role(Role::Group)
            .aria_label(format!(
                "Changes, {}, +{} −{}",
                summary.files_label(),
                summary.additions(),
                summary.deletions()
            ))
            .w_full()
            .min_w_0()
            .rounded(px(RADIUS_LG))
            .bg(moon.accent_agent_subtle)
            .px(px(10.))
            .py(px(8.))
            .gap(px(4.))
            .text_size(px(12.))
            .child(
                h_flex()
                    .min_w_0()
                    .gap(px(8.))
                    .child(icon(IconName::AgentPen, px(12.), moon.accent_agent))
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(ui_text::text!("Changes")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(colors.text)
                            .child(summary.files_label()),
                    )
                    .child(diff_stats(summary.additions(), summary.deletions(), cx))
                    .child(
                        div().ml_auto().flex_none().child(
                            SceneButton::new(
                                "orbit-changes-review",
                                ui_text::text!("Review"),
                                SceneButtonStyle::Secondary,
                            )
                            .boxed_keycap("⌘R")
                            .on_click(self.on_review),
                        ),
                    ),
            )
            .children(file_rows)
            .when(hidden > 0, |this| {
                this.child(
                    div()
                        .text_size(px(11.))
                        .text_color(tertiary(cx))
                        .child(ui_text::text!("and {count} more", count = hidden)),
                )
            })
    }
}

/// "Working… 0:42 · esc to interrupt" under the running turn.
pub fn working_line(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    elapsed: impl Into<SharedString>,
    static_phase: Option<f32>,
    cx: &App,
) -> impl IntoElement {
    let mut loader = agent_loader(id, 12.);
    if let Some(phase) = static_phase {
        loader = loader.phase_override(phase);
    }
    h_flex()
        .gap(px(6.))
        .text_size(px(12.))
        .text_color(tertiary(cx))
        .child(loader)
        .child(label.into())
        .child(elapsed.into())
        .child("·")
        .child(Kbd::new("esc"))
        .child(ui_text::text!("to interrupt"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalloutTone {
    /// Needs the person: sign in. Warning wash and ▲.
    Warning,
    /// Informational: not installed. Panel surface and ○.
    Muted,
}

pub struct CalloutAction {
    pub id: &'static str,
    pub label: SharedString,
    pub style: SceneButtonStyle,
    pub on_click: Option<SceneHandler>,
}

/// Provider callout (sign in, not installed). Never a Harvest wash: the agent is not working.
#[derive(IntoElement)]
pub struct ProviderCallout {
    id: ElementId,
    tone: CalloutTone,
    title: SharedString,
    detail: SharedString,
    detail_is_command: bool,
    actions: Vec<CalloutAction>,
}

impl ProviderCallout {
    pub fn new(
        id: impl Into<ElementId>,
        tone: CalloutTone,
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            tone,
            title: title.into(),
            detail: detail.into(),
            detail_is_command: false,
            actions: Vec::new(),
        }
    }

    /// Sets the detail in mono, for an install command the person can copy.
    pub fn command_detail(mut self) -> Self {
        self.detail_is_command = true;
        self
    }

    pub fn action(mut self, action: CalloutAction) -> Self {
        self.actions.push(action);
        self
    }
}

impl RenderOnce for ProviderCallout {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();
        let status = cx.theme().status();
        let (background, mark) = match self.tone {
            CalloutTone::Warning => (
                status.warning_background,
                icon(IconName::Warning, px(12.), status.warning).into_any_element(),
            ),
            CalloutTone::Muted => (
                moon.surface_panel,
                div()
                    .size(px(10.))
                    .rounded_full()
                    .border_1()
                    .border_color(tertiary(cx))
                    .into_any_element(),
            ),
        };
        h_flex()
            .id(self.id)
            .role(Role::Group)
            .aria_label(self.title.clone())
            .w_full()
            .min_w_0()
            .items_start()
            .gap(px(10.))
            .p(px(12.))
            .rounded(px(RADIUS_LG))
            .bg(background)
            .child(
                div()
                    .w(px(16.))
                    .h(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(mark),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.text)
                            .child(self.title),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .mb(px(8.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(colors.text_muted)
                            .when(self.detail_is_command, |this| this.font(code_font(cx)))
                            .child(self.detail),
                    )
                    .child(h_flex().flex_wrap().gap(px(6.)).children(
                        self.actions.into_iter().map(|action| {
                            SceneButton::new(action.id, action.label, action.style)
                                .on_click(action.on_click)
                        }),
                    )),
            )
    }
}

fn transcript_surface(centered: bool, cx: &App) -> gpui::Div {
    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .p(px(16.))
        .gap(px(12.))
        .bg(cx.theme().colors().editor_background)
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(cx.theme().colors().text)
        .when(centered, |this| this.justify_center())
}

fn scene_column(transcript: gpui::Div, composer: ComposerScene, cx: &App) -> gpui::Div {
    v_flex()
        .size_full()
        .bg(cx.theme().moon().surface_panel)
        .child(transcript)
        .child(composer)
}

/// Orbit card, cell 1 (transcript and composer): empty, agent ready.
pub fn empty_scene(project_name: &str, agent_name: &str, cx: &App) -> impl IntoElement {
    scene_column(
        transcript_surface(true, cx).child(OrbitEmptyState::new(
            SharedString::from(project_name.to_string()),
            SharedString::from(agent_name.to_string()),
        )),
        ComposerScene {
            draft: None,
            placeholder: composer_placeholder(ComposerState::Ready, agent_name),
            model: SharedString::new_static("Sonnet 4.5"),
            mode: AgentMode::Agent,
            context: None,
            focused: false,
        },
        cx,
    )
}

pub struct WorkingFixture {
    pub agent_name: SharedString,
    pub agent_logo: Option<IconName>,
    pub user_message: SharedString,
    pub agent_message: SharedString,
    pub approval_command: SharedString,
    pub changes: ChangesSummary,
    pub draft: SharedString,
    pub elapsed: SharedString,
    pub loader_phase: f32,
}

impl WorkingFixture {
    /// The contents of the Orbit card's "Working, needs you" cell.
    pub fn card(agent_logo: Option<IconName>) -> Self {
        Self {
            agent_name: "Claude Code".into(),
            agent_logo,
            user_message: "Add retry with exponential backoff to @client.rs".into(),
            agent_message: "I'll wrap send in a RetryPolicy and add tests.".into(),
            approval_command: "cargo fmt --all".into(),
            changes: ChangesSummary::from_hunks([
                ("src/client.rs".into(), 18, 2),
                ("src/retry.rs".into(), 0, 0),
            ]),
            draft: "Also log each retry at debug level".into(),
            elapsed: "0:42".into(),
            loader_phase: 0.25,
        }
    }
}

/// Orbit card, cell 2 (transcript and composer): working, with an approval request.
pub fn working_scene(fixture: WorkingFixture, cx: &App) -> impl IntoElement {
    let approval_title = fixture
        .approval_command
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    scene_column(
        transcript_surface(false, cx)
            .child(user_message_frame(cx).child(fixture.user_message))
            .child(
                v_flex()
                    .child(who_agent(&fixture.agent_name, fixture.agent_logo, cx))
                    .child(fixture.agent_message),
            )
            .child(
                ToolLine::new("scene-tool-read", IconName::AgentDocument, "Read 3 files")
                    .meta("0.4s"),
            )
            .child(
                ToolLine::new("scene-tool-edit", IconName::AgentPen, "Edit")
                    .target("client.rs")
                    .stats(Some((18, 2)))
                    .meta("1.1s"),
            )
            .child(
                ApprovalRow::new(
                    "scene-approval",
                    IconName::AgentTerminal,
                    "Run",
                    approval_buttons(Some(&approval_title), true),
                )
                .target(approval_title.clone())
                .detail(fixture.approval_command),
            )
            .child(
                ToolLine::new("scene-tool-test", IconName::AgentTerminal, "Run")
                    .target("cargo test -p client")
                    .status(ToolLineStatus::Running)
                    .static_phase(fixture.loader_phase)
                    .meta(fixture.elapsed.clone()),
            )
            .child(ChangesCard::new(fixture.changes))
            .child(working_line(
                "scene-working",
                ui_text::text!("Working…"),
                fixture.elapsed,
                Some(fixture.loader_phase),
                cx,
            )),
        ComposerScene {
            draft: Some(fixture.draft),
            placeholder: composer_placeholder(ComposerState::Ready, &fixture.agent_name),
            model: SharedString::new_static("Sonnet 4.5"),
            mode: AgentMode::Agent,
            context: Some(0.62),
            focused: true,
        },
        cx,
    )
}

/// Orbit card, cell 3 (transcript and composer): session error. `error_block` is the slot for
/// `agent_ui::AgentErrorBlock`.
pub fn error_scene(
    agent_name: &str,
    user_message: impl Into<SharedString>,
    error_block: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    scene_column(
        transcript_surface(false, cx)
            .child(user_message_frame(cx).child(user_message.into()))
            .child(error_block),
        ComposerScene {
            draft: None,
            placeholder: composer_placeholder(ComposerState::SessionEnded, agent_name),
            model: SharedString::new_static("gpt-5 codex"),
            mode: AgentMode::Agent,
            context: None,
            focused: false,
        },
        cx,
    )
}

/// Orbit card, cell 4 (transcript and composer): one provider signed out, one not installed.
pub fn provider_scene(
    signed_out_agent: &str,
    signed_out_detail: impl Into<SharedString>,
    fallback_agent: &str,
    missing_agent: &str,
    install_command: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    scene_column(
        transcript_surface(true, cx)
            .child(
                ProviderCallout::new(
                    "scene-callout-sign-in",
                    CalloutTone::Warning,
                    sign_in_title(signed_out_agent),
                    signed_out_detail,
                )
                .action(CalloutAction {
                    id: "scene-sign-in",
                    label: ui_text::text!("Sign in"),
                    style: SceneButtonStyle::Secondary,
                    on_click: None,
                })
                .action(CalloutAction {
                    id: "scene-use-other",
                    label: ui_text::text!("Use {agent} instead", agent = fallback_agent),
                    style: SceneButtonStyle::Ghost,
                    on_click: None,
                }),
            )
            .child(
                ProviderCallout::new(
                    "scene-callout-not-installed",
                    CalloutTone::Muted,
                    not_installed_title(missing_agent),
                    install_command,
                )
                .command_detail()
                .action(CalloutAction {
                    id: "scene-copy-install",
                    label: ui_text::text!("Copy"),
                    style: SceneButtonStyle::Secondary,
                    on_click: None,
                })
                .action(CalloutAction {
                    id: "scene-check-again",
                    label: check_again_label(),
                    style: SceneButtonStyle::Ghost,
                    on_click: None,
                }),
            ),
        ComposerScene {
            draft: None,
            placeholder: composer_placeholder(ComposerState::NeedsSignIn, signed_out_agent),
            model: SharedString::new_static("Gemini 3 Pro"),
            mode: AgentMode::Agent,
            context: None,
            focused: false,
        },
        cx,
    )
}

pub fn sign_in_title(agent_name: &str) -> SharedString {
    ui_text::text!("Sign in to {agent} to continue.", agent = agent_name)
}

pub fn not_installed_title(agent_name: &str) -> SharedString {
    ui_text::text!("{agent} isn't installed", agent = agent_name)
}

pub fn check_again_label() -> SharedString {
    ui_text::text!("I've installed it, check again")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_is_lit_only_with_content() {
        assert!(!send_enabled("", 0, 0, 0));
        assert!(!send_enabled("  \n\t ", 0, 0, 0));
        assert!(send_enabled("fix the tests", 0, 0, 0));
        assert!(send_enabled("", 1, 0, 0));
        assert!(send_enabled("   ", 0, 1, 0));
        assert!(!send_enabled("fix the tests", 1, 0, 1));
    }

    #[test]
    fn placeholder_names_the_selected_agent() {
        assert_eq!(
            composer_placeholder(ComposerState::Ready, "Claude Code").as_ref(),
            "Ask Claude Code. @ to add context, / for commands"
        );
        assert_eq!(
            composer_placeholder(ComposerState::Ready, "Codex").as_ref(),
            "Ask Codex. @ to add context, / for commands"
        );
        assert_eq!(
            composer_placeholder(ComposerState::SessionEnded, "Codex").as_ref(),
            "Session ended. Resume to continue."
        );
        assert_eq!(
            composer_placeholder(ComposerState::NeedsSignIn, "Antigravity").as_ref(),
            "Sign in to Antigravity to start a session"
        );
        assert_eq!(
            composer_placeholder(ComposerState::NotInstalled, "OpenCode").as_ref(),
            "Install OpenCode to start a session"
        );
    }

    #[test]
    fn empty_state_copy_matches_the_card() {
        assert_eq!(EMPTY_TITLE, "No satellites yet.");
        assert_eq!(
            SUGGESTIONS,
            [
                "Explain the architecture of src/",
                "Find and fix failing tests",
                "Write a README for this repo",
            ]
        );
        assert_eq!(
            empty_description("moon-core", "Claude Code").as_ref(),
            "Ask anything about moon-core. Claude Code can read, edit and run commands. You review every change."
        );
        assert!(
            empty_description("", "Codex")
                .as_ref()
                .starts_with("Ask anything about this project. Codex can")
        );
    }

    #[test]
    fn mode_labels_cover_the_three_modes_in_order() {
        assert_eq!(AGENT_MODES.map(mode_label), ["Ask", "Edit", "Agent"],);
    }

    #[test]
    fn approval_offers_allow_once_always_allow_and_deny() {
        let buttons = approval_buttons(Some("cargo fmt"), true);
        assert_eq!(
            buttons
                .iter()
                .map(|button| (button.choice, button.label.to_string(), button.keycap))
                .collect::<Vec<_>>(),
            vec![
                (
                    ApprovalChoice::AllowOnce,
                    "Allow once".to_string(),
                    Some("⌘↵")
                ),
                (
                    ApprovalChoice::AlwaysAllow,
                    "Always allow \"cargo fmt\"".to_string(),
                    None
                ),
                (ApprovalChoice::Deny, "Deny".to_string(), Some("⌘⇧⌫")),
            ]
        );
        assert_eq!(buttons[0].style, SceneButtonStyle::Human);
        assert_eq!(buttons[1].style, SceneButtonStyle::Secondary);
        assert_eq!(buttons[2].style, SceneButtonStyle::Ghost);
        assert!(buttons.iter().all(|button| button.enabled));
    }

    #[test]
    fn always_allow_is_only_for_commands_and_can_be_disabled() {
        let without_command = approval_buttons(None, true);
        assert_eq!(
            without_command
                .iter()
                .map(|button| button.choice)
                .collect::<Vec<_>>(),
            vec![ApprovalChoice::AllowOnce, ApprovalChoice::Deny]
        );
        let disabled = approval_buttons(Some("rm -rf target"), false);
        assert!(!disabled[1].enabled);
        assert!(disabled[0].enabled && disabled[2].enabled);
    }

    #[test]
    fn command_enter_allows_once_only_with_an_empty_composer() {
        assert_eq!(
            approval_for_send_shortcut(true, false),
            Some(ApprovalChoice::AllowOnce)
        );
        assert_eq!(approval_for_send_shortcut(true, true), None);
        assert_eq!(approval_for_send_shortcut(false, false), None);
        let keycap_owner = approval_buttons(Some("cargo fmt"), true)
            .into_iter()
            .find(|button| button.keycap == Some("⌘↵"))
            .map(|button| button.choice);
        assert_eq!(keycap_owner, Some(ApprovalChoice::AllowOnce));
    }

    #[test]
    fn tool_call_label_is_one_line() {
        assert_eq!(one_line_label("Read", "3 files"), "Read 3 files");
        assert_eq!(one_line_label("Read 3 files", ""), "Read 3 files");
        assert_eq!(
            one_line_label("Run", "cargo test \\\n  -p client\n"),
            "Run cargo test \\…"
        );
        assert_eq!(one_line_label("Run", "  cargo   fmt  "), "Run cargo fmt");
        let long = "x".repeat(400);
        let label = one_line_label("Run", &long);
        assert!(!label.contains('\n'));
        assert_eq!(
            label.chars().count(),
            "Run ".len() + ONE_LINE_LABEL_CHARS + 1
        );
        assert_eq!(
            ToolLine::new("tool", IconName::AgentTerminal, "Run")
                .target("cargo fmt\n--all")
                .status(ToolLineStatus::Failed)
                .accessible_label(),
            "Run cargo fmt…, failed"
        );
    }

    #[test]
    fn changes_card_sums_stats_per_file() {
        let summary = ChangesSummary::from_hunks([
            ("src/client.rs".into(), 10, 2),
            ("src/retry.rs".into(), 5, 0),
            ("src/client.rs".into(), 3, 0),
        ]);
        assert_eq!(
            summary.files,
            vec![
                ChangedFile {
                    path: "src/client.rs".into(),
                    additions: 13,
                    deletions: 2
                },
                ChangedFile {
                    path: "src/retry.rs".into(),
                    additions: 5,
                    deletions: 0
                },
            ]
        );
        assert_eq!(summary.additions(), 18);
        assert_eq!(summary.deletions(), 2);
        assert_eq!(summary.files_label().as_ref(), "2 files");
        assert_eq!(summary.hidden_files(), 0);
        let single = ChangesSummary::from_hunks([("a.rs".into(), 1, 1)]);
        assert_eq!(single.files_label().as_ref(), "1 file");
        assert!(ChangesSummary::default().is_empty());
        let many = ChangesSummary::from_hunks(
            (0..8).map(|index| (SharedString::from(format!("file{index}.rs")), 1, 0)),
        );
        assert_eq!(many.hidden_files(), 3);
    }
}
