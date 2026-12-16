use agent_spi::AgentMode;
use gpui::{App, Entity, IntoElement, ParentElement, RenderOnce, SharedString, Window, div, px};
use settings::Settings as _;
use theme::ActiveTheme as _;
use ui::{AgentAvatar, AgentAvatarSize, Label, LabelSize, prelude::*};

use crate::{AgentChatSettings, session::AgentSession};

use super::model::{self, HEADER_AVATAR_PX, HEADER_HEIGHT_PX};

#[derive(IntoElement)]
pub(crate) struct OrbitHeader {
    session: Option<Entity<AgentSession>>,
}

pub(crate) fn panel_header(session: Option<Entity<AgentSession>>) -> OrbitHeader {
    OrbitHeader { session }
}

impl RenderOnce for OrbitHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mode = self
            .session
            .as_ref()
            .map(|session| session.read(cx).agent_mode())
            .unwrap_or_else(|| AgentChatSettings::get_global(cx).default_mode);
        let (name, logo, state) = match &self.session {
            Some(session) => {
                let session = session.read(cx);
                let kind = session.kind().clone();
                let name = agent_spi::agent_registry(cx).display_name(&kind);
                let logo = model::provider_logo(&kind, cx);
                let state = model::avatar_state(session.phase(), 0, false, false);
                (name, Some(logo), state)
            }
            None => (
                SharedString::new_static("Orbit"),
                None,
                ui::AgentAvatarState::Idle,
            ),
        };
        let moon = cx.theme().moon().clone();
        let colors = cx.theme().colors().clone();
        let session = self.session;
        h_flex()
            .id("orbit-header")
            .flex_none()
            .h(px(HEADER_HEIGHT_PX))
            .w_full()
            .px(px(8.))
            .gap(px(8.))
            .items_center()
            .bg(moon.surface_panel)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                AgentAvatar::new("orbit-header-avatar", name.clone())
                    .provider_icon(logo)
                    .size(AgentAvatarSize::Custom(px(HEADER_AVATAR_PX)))
                    .state(state),
            )
            .child(
                div().min_w(px(0.)).flex_1().text_color(colors.text).child(
                    Label::new(name)
                        .size(LabelSize::Small)
                        .color(ui::Color::Default),
                ),
            )
            .child(mode_switch(session, mode, cx))
            .child(close_button(cx))
    }
}

fn mode_switch(
    session: Option<Entity<AgentSession>>,
    selected: AgentMode,
    cx: &App,
) -> impl IntoElement {
    let moon = cx.theme().moon().clone();
    let colors = cx.theme().colors().clone();
    h_flex().gap(px(2.)).children(
        [AgentMode::Ask, AgentMode::Edit, AgentMode::Agent]
            .into_iter()
            .map(move |mode| {
                let session = session.clone();
                let moon = moon.clone();
                let colors = colors.clone();
                let active = mode == selected;
                let label = mode_label(mode);
                div()
                    .id(SharedString::from(format!("orbit-mode-{label}")))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(if active {
                        moon.accent_human_text
                    } else {
                        colors.text_muted
                    })
                    .bg(if active {
                        moon.accent_human_subtle
                    } else {
                        colors.element_background
                    })
                    .child(label)
                    .on_click(move |_event, _window, cx| {
                        let Some(session) = session.clone() else {
                            return;
                        };
                        session.update(cx, |session, cx| session.set_agent_mode(mode, cx));
                    })
            }),
    )
}

fn mode_label(mode: AgentMode) -> &'static str {
    match mode {
        AgentMode::Ask => "Ask",
        AgentMode::Edit => "Edit",
        AgentMode::Agent => "Agent",
    }
}

fn close_button(cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors().clone();
    div()
        .id("orbit-header-close")
        .px(px(6.))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(colors.text_muted)
        .child("✕")
        .on_click(|_event, window, cx| {
            super::with_workspace(window, cx, |workspace, window, cx| {
                workspace.toggle_panel_focus::<crate::ChatPanel>(window, cx);
            });
        })
}
