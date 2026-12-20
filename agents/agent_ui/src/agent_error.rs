use std::time::Duration;

use gpui::{ClickEvent, FontWeight, Role};
use ui::{StatusGlyph, StatusGlyphKind, prelude::*};

/// Maximum number of monospace log excerpt lines displayed inside [`AgentErrorBlock`].
pub const AGENT_ERROR_MAX_LOG_LINES: usize = 3;
/// Maximum number of action buttons allowed inside [`AgentErrorBlock`].
pub const AGENT_ERROR_MAX_ACTIONS: usize = 2;
/// Width of one AgentError card cell (AgentError card: `.er{width:400px}`).
pub const AGENT_ERROR_CARD_WIDTH: Pixels = px(400.0);
/// Diameter of the provider avatar in the card header.
pub const AGENT_ERROR_AVATAR_SIZE: Pixels = px(26.0);
/// Width of the `status-error` ring drawn outside the avatar disc.
pub const AGENT_ERROR_RING_WIDTH: Pixels = px(2.0);

const CARD_RADIUS: Pixels = px(10.0);
const CARD_PADDING_X: Pixels = px(16.0);
const CARD_PADDING_Y: Pixels = px(14.0);
const AVATAR_COLUMN_WIDTH: Pixels = px(28.0);
const COLUMN_GAP: Pixels = px(12.0);
const ROW_GAP: Pixels = px(4.0);
const LOG_RADIUS: Pixels = px(6.0);

/// Action role inside [`AgentErrorBlock`] (AgentError card: never `Danger`, nothing is destroyed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentErrorActionKind {
    /// Hands the work back to the agent (`"Restart session"`): the `agent` button.
    RestartAgent,
    /// Something the person does themselves (`"Open settings"`): the `secondary` button.
    HumanSecondary,
    /// Human-owned primary action (e.g. `"Sign in"`).
    HumanPrimary,
    /// Low-emphasis companion action (`"How to install"`, `"View log"`): the `ghost` button.
    Ghost,
}

impl AgentErrorActionKind {
    pub fn button_style(self) -> ButtonStyle {
        match self {
            Self::RestartAgent => ButtonStyle::PrimaryAgent,
            Self::HumanSecondary => ButtonStyle::Secondary,
            Self::HumanPrimary => ButtonStyle::PrimaryHuman,
            Self::Ghost => ButtonStyle::Subtle,
        }
    }
}

/// Action button specification for [`AgentErrorBlock`].
pub struct AgentErrorAction {
    id: ElementId,
    label: SharedString,
    kind: AgentErrorActionKind,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl AgentErrorAction {
    pub fn with_kind(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        kind: AgentErrorActionKind,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind,
            on_click: None,
        }
    }

    /// Creates the agent-styled restart/retry action.
    pub fn restart_agent(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self::with_kind(id, label, AgentErrorActionKind::RestartAgent)
    }

    /// Creates a human-owned secondary action (e.g. `"Open settings"`).
    pub fn secondary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self::with_kind(id, label, AgentErrorActionKind::HumanSecondary)
    }

    /// Creates a human-owned primary action.
    pub fn primary_human(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self::with_kind(id, label, AgentErrorActionKind::HumanPrimary)
    }

    /// Creates a ghost companion action (e.g. `"View log"`).
    pub fn ghost(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self::with_kind(id, label, AgentErrorActionKind::Ghost)
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    pub fn kind(&self) -> AgentErrorActionKind {
        self.kind
    }

    pub fn label(&self) -> &SharedString {
        &self.label
    }
}

/// What actually went wrong, in terms the card can state literally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentErrorCause {
    /// The provider executable could not be launched because it is not on `PATH`.
    BinaryNotFound { binary: SharedString },
    /// The provider process ended while a session was running.
    ProcessExited {
        exit_code: Option<i32>,
        ran_for: Option<Duration>,
    },
}

/// Title, cause and reassurance of an AgentError card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentErrorCopy {
    pub title: SharedString,
    pub description: SharedString,
    pub reassurance: Option<SharedString>,
}

fn spoken_duration(duration: Duration) -> SharedString {
    let seconds = duration.as_secs();
    if seconds < 60 {
        if seconds == 1 {
            ui_text::text!("1 second")
        } else {
            ui_text::text!("{count} seconds", count = seconds)
        }
    } else if seconds < 3600 {
        let minutes = seconds / 60;
        if minutes == 1 {
            ui_text::text!("1 minute")
        } else {
            ui_text::text!("{count} minutes", count = minutes)
        }
    } else {
        let hours = seconds / 3600;
        if hours == 1 {
            ui_text::text!("1 hour")
        } else {
            ui_text::text!("{count} hours", count = hours)
        }
    }
}

/// The sentence telling the person their unreviewed agent changes survived, if there are any.
pub fn agent_error_reassurance(unreviewed_changes: usize) -> Option<SharedString> {
    match unreviewed_changes {
        0 => None,
        1 => Some(ui_text::text!("Your 1 unreviewed change is kept.")),
        count => Some(ui_text::text!(
            "Your {count} unreviewed changes are kept.",
            count = count
        )),
    }
}

/// Maps a real failure onto the card's literal copy: "Couldn't …" / "… stopped unexpectedly".
pub fn agent_error_copy(
    provider_name: &str,
    cause: &AgentErrorCause,
    unreviewed_changes: usize,
) -> AgentErrorCopy {
    let (title, description) = match cause {
        AgentErrorCause::BinaryNotFound { binary } => (
            ui_text::text!("Couldn't start {provider}", provider = provider_name),
            ui_text::text!(
                "{binary} was not found in PATH. Install it or set the path in Settings › Agents.",
                binary = binary
            ),
        ),
        AgentErrorCause::ProcessExited { exit_code, ran_for } => {
            let ran_for = ran_for.map(spoken_duration);
            let description = match (exit_code, ran_for) {
                (Some(code), Some(ran_for)) => ui_text::text!(
                    "The process exited with code {code} after {duration}.",
                    code = code,
                    duration = ran_for
                ),
                (Some(code), None) => {
                    ui_text::text!("The process exited with code {code}.", code = code)
                }
                (None, Some(ran_for)) => {
                    ui_text::text!("The process exited after {duration}.", duration = ran_for)
                }
                (None, None) => ui_text::text!("The process exited."),
            };
            (
                ui_text::text!("{provider} stopped unexpectedly", provider = provider_name),
                description,
            )
        }
    };
    AgentErrorCopy {
        title,
        description,
        reassurance: agent_error_reassurance(unreviewed_changes),
    }
}

/// The card's two actions for a cause, in display order.
pub fn agent_error_default_actions(
    cause: &AgentErrorCause,
) -> [(SharedString, AgentErrorActionKind); AGENT_ERROR_MAX_ACTIONS] {
    match cause {
        AgentErrorCause::BinaryNotFound { .. } => [
            (
                ui_text::text!("Open settings"),
                AgentErrorActionKind::HumanSecondary,
            ),
            (
                ui_text::text!("How to install"),
                AgentErrorActionKind::Ghost,
            ),
        ],
        AgentErrorCause::ProcessExited { .. } => [
            (
                ui_text::text!("Restart session"),
                AgentErrorActionKind::RestartAgent,
            ),
            (ui_text::text!("View log"), AgentErrorActionKind::Ghost),
        ],
    }
}

/// Keeps the last [`AGENT_ERROR_MAX_LOG_LINES`] non-empty lines: the end of a log is where the
/// failure is.
pub fn agent_error_log_tail(
    lines: impl IntoIterator<Item = impl Into<SharedString>>,
) -> Vec<SharedString> {
    let mut lines: Vec<SharedString> = lines
        .into_iter()
        .map(Into::into)
        .filter(|line: &SharedString| !line.trim().is_empty())
        .collect();
    let surplus = lines.len().saturating_sub(AGENT_ERROR_MAX_LOG_LINES);
    lines.drain(..surplus);
    lines
}

/// Joins the cause and the reassurance into the card's single `body-sm` paragraph.
pub fn agent_error_paragraph(
    description: &SharedString,
    reassurance: Option<&SharedString>,
) -> SharedString {
    match reassurance {
        Some(reassurance) if description.is_empty() => reassurance.clone(),
        Some(reassurance) => format!("{description} {reassurance}").into(),
        None => description.clone(),
    }
}

/// Provider logo on a 26px disc inside a `status-error` ring; `⊗` is added only in session lists.
#[derive(IntoElement)]
pub struct AgentErrorAvatar {
    id: ElementId,
    provider_name: SharedString,
    provider_icon: Option<IconName>,
    in_session_list: bool,
}

impl AgentErrorAvatar {
    pub fn new(id: impl Into<ElementId>, provider_name: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            provider_name: provider_name.into(),
            provider_icon: None,
            in_session_list: false,
        }
    }

    pub fn provider_icon(mut self, icon: impl Into<Option<IconName>>) -> Self {
        self.provider_icon = icon.into();
        self
    }

    /// Adds the `⊗` corner badge used when the avatar stands alone in a session list.
    pub fn in_session_list(mut self, in_session_list: bool) -> Self {
        self.in_session_list = in_session_list;
        self
    }

    /// 07 §16: the glyph is 56% of the badge diameter.
    pub fn glyph_size() -> Pixels {
        AGENT_ERROR_AVATAR_SIZE * 0.56
    }
}

impl RenderOnce for AgentErrorAvatar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let error = theme.status().error;
        let text = theme.colors().text;
        let disc = theme.moon().surface_elevated;
        let badge_background = theme.moon().surface_panel;
        let glyph_size: f32 = Self::glyph_size().into();

        let glyph = match self.provider_icon {
            Some(icon) => Icon::new(icon)
                .size(IconSize::Custom(rems_from_px(glyph_size)))
                .color(Color::Custom(text))
                .into_any_element(),
            None => {
                let initial: String = self
                    .provider_name
                    .chars()
                    .find(|character| character.is_alphanumeric())
                    .map(|character| character.to_uppercase().collect())
                    .unwrap_or_else(|| "A".to_string());
                Label::new(initial)
                    .size(LabelSize::Custom(rems_from_px(10.0_f32)))
                    .weight(FontWeight::SEMIBOLD)
                    .color(Color::Custom(text))
                    .into_any_element()
            }
        };

        div()
            .id(self.id)
            .relative()
            .flex_none()
            .size(AGENT_ERROR_AVATAR_SIZE)
            .role(Role::Image)
            .aria_label(SharedString::from(format!(
                "{} agent, error",
                self.provider_name
            )))
            .child(
                div()
                    .absolute()
                    .top(-AGENT_ERROR_RING_WIDTH)
                    .left(-AGENT_ERROR_RING_WIDTH)
                    .size(AGENT_ERROR_AVATAR_SIZE + AGENT_ERROR_RING_WIDTH * 2.0)
                    .rounded_full()
                    .bg(error),
            )
            .child(
                h_flex()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(disc)
                    .child(glyph),
            )
            .when(self.in_session_list, |this| {
                this.child(
                    h_flex()
                        .absolute()
                        .right(px(-5.0))
                        .bottom(px(-6.0))
                        .size(px(12.0))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(badge_background)
                        .child(StatusGlyph::new(StatusGlyphKind::Error).size(px(10.0))),
                )
            })
    }
}

/// Literal agent failure card for the Orbit transcript and session list.
///
/// Says what happened, whether the person's work is safe, and one clear next step
/// (`design/artifact/project/components/AgentError`).
#[derive(IntoElement)]
pub struct AgentErrorBlock {
    id: ElementId,
    provider_name: SharedString,
    provider_icon: Option<IconName>,
    title: SharedString,
    description: SharedString,
    reassurance: Option<SharedString>,
    log_lines: Vec<SharedString>,
    actions: Vec<AgentErrorAction>,
    in_session_list: bool,
}

impl AgentErrorBlock {
    /// Creates a new [`AgentErrorBlock`] with literal title and real-cause description.
    pub fn new(
        id: impl Into<ElementId>,
        provider_name: impl Into<SharedString>,
        title: impl Into<SharedString>,
        description: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            provider_name: provider_name.into(),
            provider_icon: None,
            title: title.into(),
            description: description.into(),
            reassurance: None,
            log_lines: Vec::new(),
            actions: Vec::new(),
            in_session_list: false,
        }
    }

    /// Creates the card for a real failure, with the card's copy for that cause.
    pub fn from_cause(
        id: impl Into<ElementId>,
        provider_name: impl Into<SharedString>,
        cause: &AgentErrorCause,
        unreviewed_changes: usize,
    ) -> Self {
        let provider_name = provider_name.into();
        let copy = agent_error_copy(&provider_name, cause, unreviewed_changes);
        let mut block = Self::new(id, provider_name, copy.title, copy.description);
        block.reassurance = copy.reassurance;
        block
    }

    /// Sets the monochrome provider logo shown in the error avatar.
    pub fn provider_icon(mut self, icon: impl Into<Option<IconName>>) -> Self {
        self.provider_icon = icon.into();
        self
    }

    /// Sets the sentence confirming unreviewed changes are safe; it follows the cause.
    pub fn reassurance(mut self, text: impl Into<SharedString>) -> Self {
        self.reassurance = Some(text.into());
        self
    }

    /// Sets the monospace log excerpt, keeping only the last 3 lines.
    pub fn log_lines(mut self, lines: impl IntoIterator<Item = impl Into<SharedString>>) -> Self {
        self.log_lines = agent_error_log_tail(lines);
        self
    }

    /// Appends an action button (at most 2 are kept).
    pub fn action(mut self, action: AgentErrorAction) -> Self {
        if self.actions.len() < AGENT_ERROR_MAX_ACTIONS {
            self.actions.push(action);
        }
        self
    }

    /// Marks the avatar with `⊗`, for cards shown as rows of a session list.
    pub fn in_session_list(mut self, in_session_list: bool) -> Self {
        self.in_session_list = in_session_list;
        self
    }

    pub fn title(&self) -> &SharedString {
        &self.title
    }

    pub fn paragraph(&self) -> SharedString {
        agent_error_paragraph(&self.description, self.reassurance.as_ref())
    }

    pub fn visible_log_lines(&self) -> &[SharedString] {
        &self.log_lines
    }

    pub fn action_kinds(&self) -> Vec<AgentErrorActionKind> {
        self.actions.iter().map(AgentErrorAction::kind).collect()
    }
}

impl RenderOnce for AgentErrorBlock {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let paragraph = self.paragraph();
        let theme = cx.theme();
        let moon = theme.moon();
        let moon_tokens = theme.moon_tokens();
        let colors = theme.colors();
        let high_contrast = moon_tokens.high_contrast;

        let avatar = AgentErrorAvatar::new("agent-error-avatar", self.provider_name)
            .provider_icon(self.provider_icon)
            .in_session_list(self.in_session_list);

        let action_buttons: Vec<AnyElement> = self
            .actions
            .into_iter()
            .take(AGENT_ERROR_MAX_ACTIONS)
            .map(|action| {
                let mut button = Button::new(action.id, action.label)
                    .style(action.kind.button_style())
                    .size(ButtonSize::Small)
                    .label_size(LabelSize::Small);
                if let Some(handler) = action.on_click {
                    button = button.on_click(handler);
                }
                button.into_any_element()
            })
            .collect();

        h_flex()
            .id(self.id)
            .role(Role::Alert)
            .aria_label(if paragraph.is_empty() {
                self.title.clone()
            } else {
                SharedString::from(format!("{}: {paragraph}", self.title))
            })
            .w_full()
            .px(CARD_PADDING_X)
            .py(CARD_PADDING_Y)
            .gap(COLUMN_GAP)
            .items_start()
            .rounded(CARD_RADIUS)
            .bg(moon.surface_panel)
            .when(high_contrast, |this| {
                this.border(moon_tokens.border_width)
                    .border_color(moon.border_control)
            })
            .child(
                div()
                    .flex_none()
                    .w(AVATAR_COLUMN_WIDTH)
                    .pt(px(1.0))
                    .child(avatar),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(ROW_GAP)
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(20.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(self.title),
                    )
                    .when(!paragraph.is_empty(), |this| {
                        this.child(
                            div()
                                .text_size(px(12.0))
                                .line_height(px(18.0))
                                .text_color(colors.text_muted)
                                .child(paragraph),
                        )
                    })
                    .when(!self.log_lines.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .w_full()
                                .mt(px(6.0))
                                .px(px(10.0))
                                .py(px(8.0))
                                .rounded(LOG_RADIUS)
                                .bg(moon.surface_sunken)
                                .children(self.log_lines.into_iter().map(|line| {
                                    div()
                                        .w_full()
                                        .font_buffer(cx)
                                        .text_size(px(11.0))
                                        .line_height(px(16.0))
                                        .text_color(colors.text_placeholder)
                                        .child(line)
                                })),
                        )
                    })
                    .when(!action_buttons.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .mt(px(8.0))
                                .gap(px(6.0))
                                .items_center()
                                .children(action_buttons),
                        )
                    }),
            )
    }
}

/// The two cells of the AgentError card, as plain data for goldens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentErrorCardCell {
    /// "Couldn't start OpenCode": binary missing from `PATH`.
    CouldNotStart,
    /// "Claude stopped unexpectedly": exit code 137 with 2 unreviewed changes.
    StoppedUnexpectedly,
}

/// Renders one AgentError card cell at the card's 400px width, with inert buttons.
pub fn agent_error_card_cell(cell: AgentErrorCardCell) -> impl IntoElement {
    let (id, provider_name, provider_icon, cause, unreviewed_changes, log_lines) = match cell {
        AgentErrorCardCell::CouldNotStart => (
            "agent-error-could-not-start",
            "OpenCode",
            IconName::AgentOpencode,
            AgentErrorCause::BinaryNotFound {
                binary: "opencode".into(),
            },
            0,
            Vec::new(),
        ),
        AgentErrorCardCell::StoppedUnexpectedly => (
            "agent-error-stopped-unexpectedly",
            "Claude",
            IconName::AgentClaude,
            AgentErrorCause::ProcessExited {
                exit_code: Some(137),
                ran_for: Some(Duration::from_secs(4 * 60)),
            },
            2,
            vec!["Killed: 9 (out of memory?)"],
        ),
    };
    let mut block = AgentErrorBlock::from_cause(id, provider_name, &cause, unreviewed_changes)
        .provider_icon(provider_icon)
        .log_lines(log_lines);
    for (index, (label, kind)) in agent_error_default_actions(&cause).into_iter().enumerate() {
        block = block.action(AgentErrorAction::with_kind((id, index), label, kind));
    }
    div().w(AGENT_ERROR_CARD_WIDTH).child(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_error_actions_never_use_danger_and_respect_caps() {
        for kind in [
            AgentErrorActionKind::RestartAgent,
            AgentErrorActionKind::HumanSecondary,
            AgentErrorActionKind::HumanPrimary,
            AgentErrorActionKind::Ghost,
        ] {
            let style = kind.button_style();
            assert_ne!(style, ButtonStyle::Danger);
            assert_ne!(style, ButtonStyle::DangerSolid);
            assert_ne!(style, ButtonStyle::Destructive);
        }

        assert_eq!(
            AgentErrorActionKind::RestartAgent.button_style(),
            ButtonStyle::PrimaryAgent
        );
        assert_eq!(
            AgentErrorActionKind::HumanSecondary.button_style(),
            ButtonStyle::Secondary
        );
        assert_eq!(
            AgentErrorActionKind::Ghost.button_style(),
            ButtonStyle::Subtle
        );

        let block = AgentErrorBlock::new(
            "err",
            "OpenCode",
            "Couldn't start OpenCode",
            "opencode was not found in PATH.",
        )
        .log_lines(["line 1", "line 2", "line 3", "line 4"])
        .action(AgentErrorAction::restart_agent(
            "restart",
            "Restart session",
        ))
        .action(AgentErrorAction::secondary("settings", "Open settings"))
        .action(AgentErrorAction::secondary("extra", "Ignored third"));

        assert_eq!(block.visible_log_lines().len(), AGENT_ERROR_MAX_LOG_LINES);
        assert_eq!(
            block.action_kinds(),
            [
                AgentErrorActionKind::RestartAgent,
                AgentErrorActionKind::HumanSecondary
            ]
        );
    }

    #[test]
    fn log_excerpt_keeps_the_last_three_non_empty_lines() {
        assert_eq!(
            agent_error_log_tail(["one", "two", "", "three", "four", "  "]),
            ["two", "three", "four"].map(SharedString::from)
        );
        assert_eq!(
            agent_error_log_tail(["Killed: 9 (out of memory?)"]),
            [SharedString::from("Killed: 9 (out of memory?)")]
        );
        assert!(agent_error_log_tail(Vec::<SharedString>::new()).is_empty());
    }

    #[test]
    fn missing_binary_maps_to_could_not_start_copy() {
        let cause = AgentErrorCause::BinaryNotFound {
            binary: "opencode".into(),
        };
        let copy = agent_error_copy("OpenCode", &cause, 0);
        assert_eq!(copy.title.as_ref(), "Couldn't start OpenCode");
        assert_eq!(
            copy.description.as_ref(),
            "opencode was not found in PATH. Install it or set the path in Settings › Agents."
        );
        assert_eq!(copy.reassurance, None);
        assert_eq!(
            agent_error_default_actions(&cause).map(|(label, kind)| (label.to_string(), kind)),
            [
                (
                    "Open settings".to_string(),
                    AgentErrorActionKind::HumanSecondary
                ),
                ("How to install".to_string(), AgentErrorActionKind::Ghost),
            ]
        );
    }

    #[test]
    fn process_exit_maps_to_stopped_unexpectedly_with_real_cause() {
        let cause = AgentErrorCause::ProcessExited {
            exit_code: Some(137),
            ran_for: Some(Duration::from_secs(4 * 60 + 12)),
        };
        let block = AgentErrorBlock::from_cause("err", "Claude", &cause, 2);
        assert_eq!(block.title().as_ref(), "Claude stopped unexpectedly");
        assert_eq!(
            block.paragraph().as_ref(),
            "The process exited with code 137 after 4 minutes. Your 2 unreviewed changes are kept."
        );
        assert_eq!(
            agent_error_default_actions(&cause).map(|(label, kind)| (label.to_string(), kind)),
            [
                (
                    "Restart session".to_string(),
                    AgentErrorActionKind::RestartAgent
                ),
                ("View log".to_string(), AgentErrorActionKind::Ghost),
            ]
        );

        for (exit_code, ran_for, expected) in [
            (Some(1), None, "The process exited with code 1."),
            (
                None,
                Some(Duration::from_secs(1)),
                "The process exited after 1 second.",
            ),
            (
                None,
                Some(Duration::from_secs(45)),
                "The process exited after 45 seconds.",
            ),
            (
                Some(-9),
                Some(Duration::from_secs(60)),
                "The process exited with code -9 after 1 minute.",
            ),
            (
                None,
                Some(Duration::from_secs(2 * 3600 + 5)),
                "The process exited after 2 hours.",
            ),
            (None, None, "The process exited."),
        ] {
            let copy = agent_error_copy(
                "Codex",
                &AgentErrorCause::ProcessExited { exit_code, ran_for },
                0,
            );
            assert_eq!(copy.title.as_ref(), "Codex stopped unexpectedly");
            assert_eq!(copy.description.as_ref(), expected);
            assert_eq!(copy.reassurance, None);
        }
    }

    #[test]
    fn reassurance_appears_only_with_unreviewed_changes_and_counts_correctly() {
        assert_eq!(agent_error_reassurance(0), None);
        assert_eq!(
            agent_error_reassurance(1).as_deref(),
            Some("Your 1 unreviewed change is kept.")
        );
        assert_eq!(
            agent_error_reassurance(12).as_deref(),
            Some("Your 12 unreviewed changes are kept.")
        );
        assert_eq!(
            agent_error_paragraph(&"Cause.".into(), Some(&"Kept.".into())).as_ref(),
            "Cause. Kept."
        );
        assert_eq!(
            agent_error_paragraph(&"Cause.".into(), None).as_ref(),
            "Cause."
        );
    }

    #[test]
    fn avatar_matches_the_card_measures() {
        assert_eq!(AGENT_ERROR_AVATAR_SIZE, px(26.0));
        assert_eq!(AGENT_ERROR_RING_WIDTH, px(2.0));
        let glyph: f32 = AgentErrorAvatar::glyph_size().into();
        assert!((glyph - 14.56).abs() < 0.01);
    }
}
