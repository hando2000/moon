use gpui::{ClickEvent, FontWeight, Role};
use ui::{AgentAvatar, AgentAvatarSize, AgentAvatarState, prelude::*};

/// Maximum number of monospace log excerpt lines displayed inside [`AgentErrorBlock`].
pub const AGENT_ERROR_MAX_LOG_LINES: usize = 3;
/// Maximum number of action buttons allowed inside [`AgentErrorBlock`].
pub const AGENT_ERROR_MAX_ACTIONS: usize = 2;

/// Action role inside [`AgentErrorBlock`] (AgentError spec: never uses `Danger` / `DangerSolid`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentErrorActionKind {
    /// Delegates work back to the agent (e.g. `"Restart session"`) — `PrimaryAgent` + `ActivityAgent` icon.
    RestartAgent,
    /// Human-owned secondary action (e.g. `"Open settings"`, `"View log"`) — `Secondary`.
    HumanSecondary,
    /// Human-owned primary action (e.g. `"Sign in"`) — `PrimaryHuman`.
    HumanPrimary,
}

impl AgentErrorActionKind {
    /// Resolves the canonical [`ButtonStyle`] for this error action (never `Danger` or `DangerSolid`).
    pub fn button_style(self) -> ButtonStyle {
        match self {
            Self::RestartAgent => ButtonStyle::PrimaryAgent,
            Self::HumanSecondary => ButtonStyle::Secondary,
            Self::HumanPrimary => ButtonStyle::PrimaryHuman,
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
    /// Creates an agent-delegation retry/restart action (`PrimaryAgent` with mandatory satellite glyph).
    pub fn restart_agent(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: AgentErrorActionKind::RestartAgent,
            on_click: None,
        }
    }

    /// Creates a human-owned secondary action (e.g. `"Open settings"`).
    pub fn secondary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: AgentErrorActionKind::HumanSecondary,
            on_click: None,
        }
    }

    /// Creates a human-owned primary action (Selene).
    pub fn primary_human(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: AgentErrorActionKind::HumanPrimary,
            on_click: None,
        }
    }

    /// Attaches a click handler to this action button.
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// Returns the action's semantic kind.
    pub fn kind(&self) -> AgentErrorActionKind {
        self.kind
    }
}

/// Literal, non-metaphorical agent failure block for Orbit transcript and session list.
///
/// Layout per `design/artifact/project/components/AgentError/README.md` & 08-review-round2 R4:
/// - 26px [`AgentAvatar`] in `Error` state (`status.error` ring + `⊗` badge)
/// - Literal title (`"Couldn't …"` / `"… stopped unexpectedly"`)
/// - Real cause description + optional data-safety reassurance
/// - Up to 3 monospace log lines
/// - Up to 2 action buttons (`PrimaryAgent` for restart, `Secondary` for human actions; never `Danger`)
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
        }
    }

    /// Sets the monochrome provider icon rendered in the 26px error avatar.
    pub fn provider_icon(mut self, icon: impl Into<Option<IconName>>) -> Self {
        self.provider_icon = icon.into();
        self
    }

    /// Sets the reassurance line confirming user edits/unreviewed changes remain safe.
    pub fn reassurance(mut self, text: impl Into<SharedString>) -> Self {
        self.reassurance = Some(text.into());
        self
    }

    /// Adds monospace diagnostic log lines (automatically capped at 3 lines).
    pub fn log_lines(
        mut self,
        lines: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        self.log_lines = lines
            .into_iter()
            .take(AGENT_ERROR_MAX_LOG_LINES)
            .map(Into::into)
            .collect();
        self
    }

    /// Appends an action button (at most 2 buttons are kept per AgentError spec).
    pub fn action(mut self, action: AgentErrorAction) -> Self {
        if self.actions.len() < AGENT_ERROR_MAX_ACTIONS {
            self.actions.push(action);
        }
        self
    }
}

impl RenderOnce for AgentErrorBlock {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let moon = theme.moon();
        let moon_tokens = theme.moon_tokens();
        let colors = theme.colors();
        let status = theme.status();
        let high_contrast = moon_tokens.high_contrast;

        let card_bg = if high_contrast {
            moon.surface_panel
        } else {
            status.error.opacity(0.08)
        };
        let border_color = if high_contrast {
            status.error
        } else {
            status.error.opacity(0.35)
        };

        let avatar = AgentAvatar::new((self.id.clone(), "error-avatar"), self.provider_name)
            .provider_icon(self.provider_icon)
            .size(AgentAvatarSize::Error26)
            .state(AgentAvatarState::Error);

        let action_buttons: Vec<AnyElement> = self
            .actions
            .into_iter()
            .take(AGENT_ERROR_MAX_ACTIONS)
            .map(|action| {
                let mut button = Button::new(action.id, action.label)
                    .style(action.kind.button_style())
                    .size(ButtonSize::Small);
                if let Some(handler) = action.on_click {
                    button = button.on_click(handler);
                }
                button.into_any_element()
            })
            .collect();

        let visible_logs: Vec<SharedString> = self
            .log_lines
            .into_iter()
            .take(AGENT_ERROR_MAX_LOG_LINES)
            .collect();

        h_flex()
            .id(self.id)
            .role(Role::Alert)
            .aria_label(self.title.clone())
            .w_full()
            .p(px(12.0))
            .gap(px(10.0))
            .items_start()
            .rounded(px(10.0))
            .bg(card_bg)
            .border(moon_tokens.border_width)
            .border_color(border_color)
            .border_l(px(2.0))
            .child(avatar)
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(px(6.0))
                    .child(
                        v_flex()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.text)
                                    .child(self.title),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(colors.text_muted)
                                    .child(self.description),
                            )
                            .when_some(self.reassurance, |this, reassurance| {
                                this.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(colors.text)
                                        .child(reassurance),
                                )
                            }),
                    )
                    .when(!visible_logs.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .w_full()
                                .px(px(8.0))
                                .py(px(6.0))
                                .gap(px(2.0))
                                .rounded(px(4.0))
                                .bg(moon.surface_sunken)
                                .border(moon_tokens.border_width)
                                .border_color(colors.border_variant)
                                .children(visible_logs.into_iter().map(|line| {
                                    div()
                                        .w_full()
                                        .truncate()
                                        .font_buffer(cx)
                                        .text_size(px(11.0))
                                        .text_color(colors.text_muted)
                                        .child(line)
                                })),
                        )
                    })
                    .when(!action_buttons.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .pt(px(2.0))
                                .gap(px(8.0))
                                .items_center()
                                .children(action_buttons),
                        )
                    }),
            )
    }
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

        let block = AgentErrorBlock::new(
            "err",
            "OpenCode",
            "Couldn't start OpenCode",
            "`opencode` was not found in PATH.",
        )
        .log_lines(["line 1", "line 2", "line 3", "line 4"])
        .action(AgentErrorAction::restart_agent("restart", "Restart session"))
        .action(AgentErrorAction::secondary("settings", "Open settings"))
        .action(AgentErrorAction::secondary("extra", "Ignored third"));

        assert_eq!(block.log_lines.len(), AGENT_ERROR_MAX_LOG_LINES);
        assert_eq!(block.actions.len(), AGENT_ERROR_MAX_ACTIONS);
    }
}
