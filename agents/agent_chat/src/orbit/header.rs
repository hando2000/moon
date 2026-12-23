use gpui::{
    Anchor, AnyElement, App, AppContext as _, Entity, IntoElement, ParentElement, RenderOnce,
    SharedString, Window, point, px,
};
use settings::Settings as _;
use ui::{ContextMenu, IconName, PopoverMenu, prelude::*};

use crate::{
    AgentChatSettings,
    chat_style::Chip,
    model_picker::{ModelPicker, Selection},
    session::{AgentSession, AgentStore},
    turn_usage::TurnUsageCard,
    usage_rings::ContextCard,
};

use super::model;
use super::scene::{self, OrbitHeaderScene, OrbitHeaderSlots, UsageTone};

#[derive(IntoElement)]
pub(crate) struct OrbitHeader {
    session: Option<Entity<AgentSession>>,
}

pub(crate) fn panel_header(session: Option<Entity<AgentSession>>) -> OrbitHeader {
    OrbitHeader { session }
}

/// The model the header names. An agent with no catalog entry and no explicit choice runs its
/// own default, so the header says so instead of repeating the agent's name.
fn model_label(
    session: &AgentSession,
    store: Option<&Entity<AgentStore>>,
    cx: &App,
) -> SharedString {
    let settings = session.settings();
    let selection =
        store.map(|store| Selection::resolve(store.read(cx).models(session.kind()), settings));
    match (
        selection.and_then(|selection| selection.model),
        &settings.model,
    ) {
        (Some(model), _) => model.label.into(),
        (None, Some(id)) => id.clone().into(),
        (None, None) => ui_text::text!("Default model"),
    }
}

fn header_scene(session: Option<&Entity<AgentSession>>, cx: &App) -> Option<OrbitHeaderScene> {
    let registry = agent_spi::agent_registry(cx);
    match session {
        Some(session) => {
            let session = session.read(cx);
            let kind = session.kind().clone();
            let store = AgentStore::try_global(cx);
            let usage_fraction = session
                .metadata()
                .context
                .and_then(|snapshot| snapshot.fraction())
                .map(|fraction| (fraction as f32).clamp(0.0, 1.0));
            Some(OrbitHeaderScene {
                name: registry.display_name(&kind),
                logo: Some(model::provider_logo(&kind, cx)),
                model: Some(model_label(session, store.as_ref(), cx)),
                usage_fraction,
                usage_tone: usage_fraction.map_or(UsageTone::Calm, model::usage_tone),
            })
        }
        None => {
            let kind = super::default_provider(cx)?;
            Some(OrbitHeaderScene {
                name: registry.display_name(&kind),
                logo: Some(model::provider_logo(&kind, cx)),
                model: None,
                usage_fraction: None,
                usage_tone: UsageTone::Calm,
            })
        }
    }
}

fn agent_menu(name: SharedString, cx: &App) -> AnyElement {
    PopoverMenu::new("orbit-header-agent")
        .trigger(
            Chip::new(
                "orbit-header-agent-trigger",
                6.,
                scene::header_agent_label(name, cx).px(px(4.)).h(px(24.)),
            )
            .tooltip(ui_text::text!("New session with another agent")),
        )
        .anchor(Anchor::TopLeft)
        .menu(|window, cx| {
            let registry = agent_spi::agent_registry(cx);
            let agents = AgentChatSettings::get_global(cx).visible_agents(cx);
            Some(ContextMenu::build(window, cx, move |menu, _, _| {
                agents.into_iter().fold(menu, |menu, kind| {
                    let label = registry.display_name(&kind);
                    menu.entry(label, None, move |window, cx| {
                        let kind = kind.clone();
                        super::with_workspace(window, cx, move |workspace, window, cx| {
                            crate::chat_panel::open_new_chat_in_panel(workspace, kind, window, cx);
                        });
                    })
                })
            }))
        })
        .into_any_element()
}

fn model_menu(
    label: SharedString,
    session: Entity<AgentSession>,
    store: Entity<AgentStore>,
    cx: &App,
) -> AnyElement {
    PopoverMenu::new("orbit-header-model")
        .trigger(
            Chip::new(
                "orbit-header-model-trigger",
                6.,
                scene::header_model_label(label, cx).px(px(4.)).h(px(24.)),
            )
            .shrinkable()
            .tooltip(ui_text::text!("Model")),
        )
        .anchor(Anchor::TopLeft)
        .attach(Anchor::BottomLeft)
        .offset(point(px(0.), px(6.)))
        .menu(move |window, cx| {
            let session = session.clone();
            let store = store.clone();
            Some(cx.new(|cx| ModelPicker::new(session, store, window, cx)))
        })
        .into_any_element()
}

fn usage_menu(
    fraction: f32,
    tone: UsageTone,
    session: Entity<AgentSession>,
    cx: &App,
) -> AnyElement {
    PopoverMenu::new("orbit-header-usage")
        .trigger(
            Chip::new(
                "orbit-header-usage-trigger",
                6.,
                scene::header_usage(fraction, tone, cx)
                    .px(px(4.))
                    .h(px(24.)),
            )
            .tooltip(ui_text::text!("Context used by this session")),
        )
        .anchor(Anchor::TopRight)
        .attach(Anchor::BottomRight)
        .offset(point(px(0.), px(6.)))
        .menu(move |_window, cx| {
            let context = session.read(cx).metadata().context;
            Some(cx.new(|cx| ContextCard::new(context, cx)))
        })
        .into_any_element()
}

/// Moon measures the turns of an agent whose loop it runs, so its popover has more to say.
fn turn_usage_menu(
    fraction: Option<f32>,
    tone: UsageTone,
    session: Entity<AgentSession>,
    cx: &App,
) -> AnyElement {
    let label = match fraction {
        Some(fraction) => scene::header_usage(fraction, tone, cx),
        None => scene::header_action_icon(IconName::Info, cx),
    };
    PopoverMenu::new("orbit-header-turn-usage")
        .trigger(
            Chip::new(
                "orbit-header-turn-usage-trigger",
                6.,
                label.px(px(4.)).h(px(24.)),
            )
            .tooltip(ui_text::text!("Usage of the last turn")),
        )
        .anchor(Anchor::TopRight)
        .attach(Anchor::BottomRight)
        .offset(point(px(0.), px(6.)))
        .menu(move |_window, cx| {
            let session = session.read(cx).change_session_key();
            Some(cx.new(|cx| TurnUsageCard::new(session, cx)))
        })
        .into_any_element()
}

fn overflow_menu(has_session: bool, cx: &App) -> AnyElement {
    PopoverMenu::new("orbit-header-menu")
        .trigger(
            Chip::new(
                "orbit-header-menu-trigger",
                6.,
                scene::header_action_icon(IconName::Ellipsis, cx),
            )
            .tooltip(ui_text::text!("More")),
        )
        .anchor(Anchor::TopRight)
        .attach(Anchor::BottomRight)
        .offset(point(px(0.), px(6.)))
        .menu(move |window, cx| {
            Some(ContextMenu::build(window, cx, move |menu, _, _| {
                menu.entry(ui_text::text!("New Session"), None, |window, cx| {
                    super::with_workspace(window, cx, |workspace, window, cx| {
                        super::open_new_session(workspace, window, cx);
                    });
                })
                .when(has_session, |menu| {
                    menu.entry(ui_text::text!("Open in Tab"), None, |window, cx| {
                        super::with_workspace(window, cx, |workspace, window, cx| {
                            let active_chat = workspace
                                .panel::<crate::ChatPanel>(cx)
                                .and_then(|panel| panel.read(cx).active_chat(cx));
                            if let Some(view) = active_chat {
                                crate::chat_panel::move_chat_to_tab(workspace, view, window, cx);
                            }
                        });
                    })
                })
                .separator()
                .entry(ui_text::text!("Agent Settings"), None, |window, cx| {
                    crate::agent_panel::open_agent_chat_settings(window, cx);
                })
            }))
        })
        .into_any_element()
}

fn header_actions(has_session: bool, cx: &App) -> AnyElement {
    h_flex()
        .flex_none()
        .gap(px(8.))
        .child(
            Chip::new(
                "orbit-header-sessions",
                6.,
                scene::header_action_icon(IconName::Menu, cx),
            )
            .tooltip(ui_text::text!("Sessions"))
            .on_click(|_event, window, cx| {
                window.dispatch_action(Box::new(crate::ToggleFocus), cx);
            }),
        )
        .child(overflow_menu(has_session, cx))
        .child(
            div().debug_selector(|| "orbit-header-close".into()).child(
                Chip::new(
                    "orbit-header-close",
                    6.,
                    scene::header_action_icon(IconName::Close, cx),
                )
                .tooltip(ui_text::text!("Close"))
                .on_click(|_event, window, cx| {
                    super::with_workspace(window, cx, |workspace, window, cx| {
                        workspace.close_panel::<crate::ChatPanel>(window, cx);
                    });
                }),
            ),
        )
        .into_any_element()
}

impl RenderOnce for OrbitHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(header_scene) = header_scene(self.session.as_ref(), cx) else {
            return div().into_any_element();
        };
        let store = AgentStore::try_global(cx);
        let slots = OrbitHeaderSlots {
            agent: Some(agent_menu(header_scene.name.clone(), cx)),
            model: self
                .session
                .clone()
                .zip(store)
                .zip(header_scene.model.clone())
                .map(|((session, store), label)| model_menu(label, session, store, cx)),
            usage: self.session.clone().and_then(|session| {
                if session.read(cx).is_native() {
                    Some(turn_usage_menu(
                        header_scene.usage_fraction,
                        header_scene.usage_tone,
                        session,
                        cx,
                    ))
                } else {
                    header_scene
                        .usage_fraction
                        .map(|fraction| usage_menu(fraction, header_scene.usage_tone, session, cx))
                }
            }),
            actions: Some(header_actions(self.session.is_some(), cx)),
        };
        scene::orbit_header(header_scene, slots).into_any_element()
    }
}

/// The 32px title strip the panel shows under the header while one session fills it.
pub(crate) fn session_strip(session: &Entity<AgentSession>, cx: &App) -> gpui::Div {
    let title = crate::session::display_title(&session.read(cx).metadata().title);
    scene::session_strip(title, None, cx)
}
