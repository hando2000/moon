use agent_spi::{AgentProfileId, SessionPhase, SessionSummary};
use gpui::{
    AnyElement, App, BoxShadow, Div, FontWeight, Hsla, IntoElement, ParentElement, Pixels,
    RenderOnce, SharedString, Styled, Window, div, point, px, rgb,
};
use theme::ActiveTheme;
use ui::{Kbd, PhaseLoader, PhaseLoaderVariant, prelude::*};

pub const TITLE_BAR_SIDE_WIDTH: Pixels = px(300.0);
pub const MOON_BAR_PLACEHOLDER: &str = "Search files, commands, symbols…";
pub const MOON_BAR_MODE_HINTS: &str = "> @ # : /";
const AGENT_STATUS_HEIGHT: Pixels = px(24.0);
const AGENT_STATUS_ICON_SIZE: Pixels = px(14.0);
const AGENT_STATUS_LOADER_SIZE: Pixels = px(12.0);
const LAYER_SWITCH_SEGMENT_HEIGHT: Pixels = px(22.0);
/// Scenes pin the phase loader so goldens do not depend on the animation clock.
const SCENE_PHASE: f32 = 0.25;

/// The project shown left of the Moon Bar: "moon-core ⎇ main", with a dot when the tree is dirty.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectIdentity {
    pub name: SharedString,
    pub branch: Option<SharedString>,
    pub dirty: bool,
}

/// The right slot of the title bar. Clicking it opens Orbit.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentStatus {
    Idle {
        provider: SharedString,
        icon: IconName,
    },
    Working {
        provider: SharedString,
        detail: Option<SharedString>,
    },
    NeedsYou {
        provider: SharedString,
    },
}

impl AgentStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Idle { provider, .. } => provider.to_string(),
            Self::Working {
                provider,
                detail: Some(detail),
            } => format!("{provider} · {detail}"),
            Self::Working {
                provider,
                detail: None,
            } => provider.to_string(),
            Self::NeedsYou { provider } => {
                ui_text::text!("{provider} needs you", provider = provider).to_string()
            }
        }
    }
}

/// The session the status slot is about: one waiting on the person wins over a working one.
pub fn leading_session(sessions: &[SessionSummary]) -> Option<&SessionSummary> {
    sessions
        .iter()
        .find(|session| matches!(session.phase, SessionPhase::WaitingInput))
        .or_else(|| {
            sessions.iter().find(|session| {
                matches!(
                    session.phase,
                    SessionPhase::Working | SessionPhase::WarmingUp
                )
            })
        })
}

/// With no [`leading_session`], the slot shows the first ready provider, or nothing when no
/// provider is ready.
pub fn agent_status_from_sessions(
    sessions: &[SessionSummary],
    provider_name: impl Fn(&AgentProfileId) -> SharedString,
    idle_provider: Option<(SharedString, IconName)>,
) -> Option<AgentStatus> {
    if let Some(session) = leading_session(sessions) {
        let provider = provider_name(&session.provider);
        if matches!(session.phase, SessionPhase::WaitingInput) {
            return Some(AgentStatus::NeedsYou { provider });
        }
        let detail = (!session.title.trim().is_empty()).then(|| session.title.clone());
        return Some(AgentStatus::Working { provider, detail });
    }
    idle_provider.map(|(provider, icon)| AgentStatus::Idle { provider, icon })
}

pub fn project_name_label(name: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(13.0))
        .line_height(px(16.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().colors().text)
        .whitespace_nowrap()
        .child(name.into())
}

/// The title of a window with no project (Home): the word "Moon", dimmed.
pub fn no_project_label(cx: &App) -> Div {
    project_name_label(SharedString::new_static("Moon"), cx)
        .text_color(cx.theme().colors().text_muted)
}

pub fn branch_label(branch: impl Into<SharedString>, dirty: bool, cx: &App) -> Div {
    let tertiary = cx.theme().colors().text_placeholder;
    h_flex()
        .gap(px(4.0))
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(tertiary)
        .whitespace_nowrap()
        .child(
            Icon::new(IconName::GitBranch)
                .size(IconSize::Custom(rems_from_px(px(12.0))))
                .color(Color::Custom(tertiary)),
        )
        .child(branch.into())
        .when(dirty, |this| {
            this.child(div().size(px(6.0)).rounded_full().bg(tertiary).flex_none())
        })
}

/// The Moon Bar trigger pill without its click handling, shared by the live title bar and
/// [`TitleBarScene`].
pub fn moon_bar_trigger(width: Pixels, shortcut: Option<SharedString>, cx: &App) -> Div {
    let colors = cx.theme().colors();
    let show_hints = width >= px(420.0);
    h_flex()
        .w(width)
        .h(workspace::moon_frame::MOON_BAR_TRIGGER_HEIGHT)
        .flex_none()
        .px(px(10.0))
        .gap(px(8.0))
        .items_center()
        .rounded(px(8.0))
        .border_1()
        .border_color(colors.border_variant)
        .bg(cx.theme().moon().surface_sunken)
        .text_size(px(13.0))
        .text_color(colors.text_placeholder)
        .whitespace_nowrap()
        .overflow_hidden()
        .child(
            Icon::new(IconName::MagnifyingGlass)
                .size(IconSize::Custom(rems_from_px(px(14.0))))
                .color(Color::Custom(colors.text_placeholder)),
        )
        .child(ui_text::text!("Search files, commands, symbols…"))
        .when(show_hints, |this| {
            this.child(
                div()
                    .text_color(colors.text_disabled)
                    .child(MOON_BAR_MODE_HINTS),
            )
        })
        .child(div().flex_1())
        .when_some(shortcut, |this, shortcut| this.child(Kbd::new(shortcut)))
}

fn needs_you_dot(cx: &App) -> impl IntoElement {
    let moon = cx.theme().moon();
    div()
        .size(px(6.0))
        .flex_none()
        .rounded_full()
        .bg(moon.accent_agent)
        .shadow(vec![BoxShadow {
            color: moon.accent_agent_subtle,
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(3.0),
            inset: false,
        }])
}

/// The agent status pill: idle provider logo and name, Harvest working pill with a phase loader
/// and the Orbit keycap, or "● Codex needs you".
pub fn agent_status_pill(
    status: &AgentStatus,
    orbit_shortcut: Option<SharedString>,
    phase_override: Option<f32>,
    cx: &App,
) -> Div {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let pill = h_flex()
        .flex_none()
        .h(AGENT_STATUS_HEIGHT)
        .px(px(8.0))
        .gap(px(6.0))
        .items_center()
        .rounded(px(6.0))
        .text_size(px(12.0))
        .whitespace_nowrap()
        .text_color(colors.text_muted);
    let label = status.label();
    match status {
        AgentStatus::Idle { icon, .. } => pill
            .child(
                Icon::new(*icon)
                    .size(IconSize::Custom(rems_from_px(AGENT_STATUS_ICON_SIZE)))
                    .color(Color::Custom(colors.text_muted)),
            )
            .child(label),
        AgentStatus::Working { .. } => {
            let loader = PhaseLoader::new("title-bar-agent-phase")
                .size(AGENT_STATUS_LOADER_SIZE)
                .variant(PhaseLoaderVariant::Agent);
            let loader = match phase_override {
                Some(phase) => loader.phase_override(phase),
                None => loader,
            };
            pill.text_color(moon.accent_agent)
                .bg(moon.accent_agent_subtle)
                .child(loader)
                .child(label)
                .when_some(orbit_shortcut, |this, shortcut| {
                    this.child(div().ml(px(4.0)).child(Kbd::new(shortcut)))
                })
        }
        AgentStatus::NeedsYou { .. } => pill
            .text_color(colors.text)
            .bg(colors.ghost_element_hover)
            .child(needs_you_dot(cx))
            .child(label),
    }
}

/// The frame of the "Code | Studio" switch; [`layer_switch_segment`]s go inside.
pub fn layer_switch(cx: &App) -> Div {
    h_flex()
        .flex_none()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded(px(8.0))
        .bg(cx.theme().moon().surface_sunken)
}

pub fn layer_switch_segment(label: SharedString, selected: bool, cx: &App) -> Div {
    let colors = cx.theme().colors();
    h_flex()
        .flex_none()
        .h(LAYER_SWITCH_SEGMENT_HEIGHT)
        .px(px(10.0))
        .items_center()
        .rounded(px(6.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .map(|this| {
            if selected {
                this.bg(colors.element_selected).text_color(colors.text)
            } else {
                this.text_color(colors.text_muted)
            }
        })
        .child(label)
}

/// A center layer's own status in the right slot, such as "2 working · 1 needs you".
pub fn layer_status_pill(text: SharedString, needs_person: bool, cx: &App) -> Div {
    let colors = cx.theme().colors();
    h_flex()
        .flex_none()
        .h(AGENT_STATUS_HEIGHT)
        .px(px(8.0))
        .gap(px(6.0))
        .items_center()
        .rounded(px(6.0))
        .text_size(px(12.0))
        .whitespace_nowrap()
        .map(|this| {
            if needs_person {
                this.text_color(colors.text)
                    .bg(colors.ghost_element_hover)
                    .child(needs_you_dot(cx))
            } else {
                this.text_color(colors.text_muted)
            }
        })
        .child(text)
}

pub fn agent_status_aria_label(status: &AgentStatus) -> SharedString {
    ui_text::text!("{status}. Open Orbit", status = status.label())
}

fn traffic_lights() -> impl IntoElement {
    let light: Hsla = rgb(0x3a3a44).into();
    h_flex()
        .gap(px(8.0))
        .flex_none()
        .children((0..3).map(move |_| div().size(px(12.0)).rounded_full().bg(light)))
}

/// A title bar drawn from plain data, for the Chrome card's "title-bar" cells.
#[derive(IntoElement, Clone, Debug, PartialEq)]
pub struct TitleBarScene {
    pub project: Option<ProjectIdentity>,
    pub agent: Option<AgentStatus>,
    pub layer: Option<LayerScene>,
}

/// A registered center layer as the title bar shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerScene {
    pub label: SharedString,
    pub shown: bool,
    pub status: SharedString,
    pub needs_person: bool,
}

impl TitleBarScene {
    fn moon_core(branch: &'static str, dirty: bool) -> ProjectIdentity {
        ProjectIdentity {
            name: SharedString::new_static("moon-core"),
            branch: Some(SharedString::new_static(branch)),
            dirty,
        }
    }

    pub fn idle() -> Self {
        Self {
            project: Some(Self::moon_core("main", false)),
            agent: Some(AgentStatus::Idle {
                provider: SharedString::new_static("Claude Code"),
                icon: IconName::AgentClaude,
            }),
            layer: None,
        }
    }

    pub fn working() -> Self {
        Self {
            project: Some(Self::moon_core("feat/retry", true)),
            agent: Some(AgentStatus::Working {
                provider: SharedString::new_static("Claude Code"),
                detail: Some(SharedString::new_static("editing client.rs")),
            }),
            layer: None,
        }
    }

    pub fn needs_you() -> Self {
        Self {
            project: Some(Self::moon_core("main", false)),
            agent: Some(AgentStatus::NeedsYou {
                provider: SharedString::new_static("Codex"),
            }),
            layer: None,
        }
    }

    pub fn no_project() -> Self {
        Self {
            project: None,
            agent: None,
            layer: None,
        }
    }

    /// The four rows of the Chrome card: idle, working, needs you, no project.
    pub fn card_rows() -> Vec<(&'static str, Self)> {
        vec![
            ("idle", Self::idle()),
            ("working", Self::working()),
            ("needs you", Self::needs_you()),
            ("no project", Self::no_project()),
        ]
    }
}

impl RenderOnce for TitleBarScene {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let has_project = self.project.is_some();
        let identity: AnyElement = match &self.project {
            Some(project) => h_flex()
                .gap(px(8.0))
                .child(ui::MoonMark::small())
                .child(crate::title_controls::ProjectButton::new(
                    "title-bar-scene-project",
                    project.name.clone(),
                ))
                .when_some(project.branch.clone(), |this, branch| {
                    this.child(branch_label(branch, project.dirty, cx))
                })
                .into_any_element(),
            None => h_flex()
                .gap(px(8.0))
                .child(ui::MoonMark::small())
                .child(no_project_label(cx))
                .into_any_element(),
        };
        h_flex()
            .w_full()
            .h(workspace::moon_frame::TITLE_BAR_HEIGHT)
            .px(px(12.0))
            .items_center()
            .bg(colors.title_bar_background)
            .font_ui(cx)
            .child(
                h_flex()
                    .map(|this| match self.layer {
                        // The switch must not slide under the Moon Bar.
                        Some(_) => this.min_w(TITLE_BAR_SIDE_WIDTH),
                        None => this.w(TITLE_BAR_SIDE_WIDTH),
                    })
                    .flex_none()
                    .gap(px(14.0))
                    .child(traffic_lights())
                    .child(identity)
                    .when_some(self.layer.as_ref(), |this, layer| {
                        this.child(
                            layer_switch(cx)
                                .child(layer_switch_segment(
                                    ui_text::text!("Code"),
                                    !layer.shown,
                                    cx,
                                ))
                                .child(layer_switch_segment(layer.label.clone(), layer.shown, cx)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .justify_center()
                    .when(has_project, |this| {
                        this.child(moon_bar_trigger(
                            workspace::moon_frame::MOON_BAR_TRIGGER_WIDTH,
                            Some(SharedString::new_static("⌘P")),
                            cx,
                        ))
                    }),
            )
            .child(
                h_flex()
                    .w(TITLE_BAR_SIDE_WIDTH)
                    .flex_none()
                    .justify_end()
                    .gap(px(4.0))
                    .when_some(self.layer.as_ref(), |this, layer| {
                        this.child(layer_status_pill(
                            layer.status.clone(),
                            layer.needs_person,
                            cx,
                        ))
                    })
                    .when_some(self.agent.as_ref(), |this, status| {
                        this.child(agent_status_pill(
                            status,
                            Some(SharedString::new_static("⌥⌘0")),
                            Some(SCENE_PHASE),
                            cx,
                        ))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_spi::SessionHandle;

    fn session(provider: &str, phase: SessionPhase, title: &str) -> SessionSummary {
        SessionSummary {
            handle: SessionHandle(SharedString::from(format!("{provider}-session"))),
            provider: AgentProfileId::new(provider),
            title: SharedString::from(title.to_string()),
            phase,
            pending_review: 0,
            finished_while_away: false,
        }
    }

    fn name(id: &AgentProfileId) -> SharedString {
        match id.as_str() {
            "claude-code" => SharedString::new_static("Claude Code"),
            "codex" => SharedString::new_static("Codex"),
            other => SharedString::from(other.to_string()),
        }
    }

    fn idle_claude() -> Option<(SharedString, IconName)> {
        Some((
            SharedString::new_static("Claude Code"),
            IconName::AgentClaude,
        ))
    }

    #[test]
    fn labels_follow_the_card() {
        assert_eq!(
            TitleBarScene::idle().agent.map(|a| a.label()).as_deref(),
            Some("Claude Code")
        );
        assert_eq!(
            TitleBarScene::working().agent.map(|a| a.label()).as_deref(),
            Some("Claude Code · editing client.rs")
        );
        assert_eq!(
            TitleBarScene::needs_you()
                .agent
                .map(|a| a.label())
                .as_deref(),
            Some("Codex needs you")
        );
        assert_eq!(TitleBarScene::no_project().agent, None);
    }

    #[test]
    fn no_sessions_means_idle_or_nothing() {
        assert_eq!(
            agent_status_from_sessions(&[], name, idle_claude()),
            Some(AgentStatus::Idle {
                provider: "Claude Code".into(),
                icon: IconName::AgentClaude
            })
        );
        assert_eq!(agent_status_from_sessions(&[], name, None), None);
        let finished = [session("claude-code", SessionPhase::Ready, "done")];
        assert!(matches!(
            agent_status_from_sessions(&finished, name, idle_claude()),
            Some(AgentStatus::Idle { .. })
        ));
    }

    #[test]
    fn working_session_shows_its_title() {
        let sessions = [session(
            "claude-code",
            SessionPhase::Working,
            "editing client.rs",
        )];
        assert_eq!(
            agent_status_from_sessions(&sessions, name, idle_claude()),
            Some(AgentStatus::Working {
                provider: "Claude Code".into(),
                detail: Some("editing client.rs".into()),
            })
        );
        let untitled = [session("codex", SessionPhase::WarmingUp, "  ")];
        assert_eq!(
            agent_status_from_sessions(&untitled, name, None).map(|status| status.label()),
            Some("Codex".to_string())
        );
    }

    #[test]
    fn waiting_session_wins_over_working() {
        let sessions = [
            session("claude-code", SessionPhase::Working, "editing client.rs"),
            session("codex", SessionPhase::WaitingInput, "review"),
        ];
        assert_eq!(
            agent_status_from_sessions(&sessions, name, idle_claude()),
            Some(AgentStatus::NeedsYou {
                provider: "Codex".into()
            })
        );
    }

    #[test]
    fn leading_session_prefers_the_one_waiting() {
        let sessions = [
            session("claude-code", SessionPhase::Working, "editing"),
            session("codex", SessionPhase::WaitingInput, "review"),
        ];
        assert_eq!(
            leading_session(&sessions).map(|session| session.title.as_ref()),
            Some("review")
        );
        assert_eq!(
            leading_session(&sessions[..1]).map(|session| session.title.as_ref()),
            Some("editing")
        );
        assert!(leading_session(&[session("codex", SessionPhase::Ready, "done")]).is_none());
    }

    #[test]
    fn card_rows_follow_the_card() {
        let rows = TitleBarScene::card_rows();
        assert_eq!(rows.len(), 4);
        let working = &rows[1].1;
        let project = working.project.as_ref().expect("working row has a project");
        assert_eq!(project.branch.as_deref(), Some("feat/retry"));
        assert!(project.dirty);
        assert!(rows[3].1.project.is_none());
    }
}
