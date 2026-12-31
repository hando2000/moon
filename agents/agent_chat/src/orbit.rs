mod chat_list;
mod header;
mod model;
mod rail;
pub mod scene;

use std::rc::Rc;

use agent_spi::{AgentProfileId, SessionDirectory};
use gpui::{App, AppContext as _, Context, Entity, SharedString, Window, px};
use moon_kernel::EffectScope;
use settings::Settings as _;
use workspace::{MultiWorkspace, Panel, Workspace};

use crate::{AgentChatSettings, session::AgentSession};

pub(crate) use header::{close_button, overflow_menu};
pub(crate) use model::{limits_label, provider_logo};
use rail::OrbitRail;
pub(crate) use scene::{EDITOR_MIN_PX, PANEL_MIN_PX, PANEL_WIDTH_PX};

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace
            .register_action(
                |workspace, _: &moon_actions::agent::NewSession, window, cx| {
                    if crate::chats::agent_chat_enabled(cx) {
                        open_new_session(workspace, window, cx);
                    }
                },
            )
            .register_action(
                |workspace, _: &moon_actions::agent::ToggleOrbit, window, cx| {
                    if crate::chats::agent_chat_enabled(cx) {
                        toggle_orbit(workspace, window, cx);
                    }
                },
            )
            .register_action(
                |workspace, action: &moon_actions::agent::SetMode, _window, cx| {
                    if let Some(session) = focused_session(workspace, cx) {
                        let mode = action.0;
                        session.update(cx, |session, cx| session.set_agent_mode(mode, cx));
                    }
                },
            )
            .register_action(
                |workspace, _: &moon_actions::agent::NextSession, window, cx| {
                    cycle_session(workspace, 1, window, cx);
                },
            )
            .register_action(
                |workspace, _: &moon_actions::agent::PrevSession, window, cx| {
                    cycle_session(workspace, -1, window, cx);
                },
            );
    })
    .detach();
}

pub(crate) fn register_rail(
    directory: Entity<SessionDirectory>,
    effects: &mut EffectScope,
    cx: &mut App,
) {
    workspace_spi::register_edge_rail(
        effects,
        cx,
        workspace_spi::EdgeRailSpec {
            id: SharedString::new_static("orbit"),
            side: workspace_spi::EdgeSide::Right,
            width: px(scene::RAIL_WIDTH_PX),
            order: 0,
            pending_badge: Some(Rc::new({
                let directory = directory.clone();
                move |cx| {
                    directory
                        .read(cx)
                        .0
                        .sessions(cx)
                        .iter()
                        .map(|session| session.pending_review)
                        .sum()
                }
            })),
            build: Rc::new(move |_window, cx| {
                let directory = directory.clone();
                cx.new(|cx| OrbitRail::new(directory, cx)).into()
            }),
        },
    );
}

fn chat_dock_is_open(workspace: &Workspace, cx: &App) -> bool {
    let key = <crate::ChatPanel as Panel>::panel_key();
    workspace.all_docks().iter().any(|dock| {
        dock.read(cx)
            .visible_panel()
            .is_some_and(|panel| panel.panel_key() == key)
    })
}

fn toggle_orbit(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    // A chat under a center layer is not on screen, so there is nothing to close.
    if workspace.shown_center_layer().is_none() && chat_dock_is_open(workspace, cx) {
        workspace.close_panel::<crate::ChatPanel>(window, cx);
    } else {
        workspace.reveal_panel::<crate::ChatPanel>(window, cx);
    }
}

pub(crate) fn open_new_session(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(kind) = default_provider(cx) else {
        return;
    };
    open_session_with(workspace, kind, window, cx);
}

pub(crate) fn open_session_with(
    workspace: &mut Workspace,
    kind: AgentProfileId,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(session) = crate::chats::empty_chat(workspace, &kind, cx) {
        crate::chats::open_chat(workspace, session, window, cx);
        return;
    }
    let Some(session) = crate::chats::create_session(workspace, kind, window, cx) else {
        return;
    };
    let mode = AgentChatSettings::get_global(cx).default_mode;
    session.update(cx, |session, cx| session.set_agent_mode(mode, cx));
    crate::chats::open_chat(workspace, session, window, cx);
}

pub(crate) fn default_provider(cx: &App) -> Option<AgentProfileId> {
    let settings = AgentChatSettings::get_global(cx);
    if let Some(name) = settings.default_agent.as_deref() {
        let id = AgentProfileId::new(name);
        if agent_spi::agent_registry(cx).contains(&id) {
            return Some(id);
        }
    }
    settings.visible_agents(cx).into_iter().next()
}

pub(crate) fn focused_session(workspace: &Workspace, cx: &App) -> Option<Entity<AgentSession>> {
    if let Some(chat) = workspace
        .active_item(cx)
        .and_then(|item| item.downcast::<crate::ChatView>())
    {
        if !chat.read(cx).is_subagent() {
            return Some(chat.read(cx).session().clone());
        }
    }
    workspace
        .panel::<crate::ChatPanel>(cx)
        .and_then(|panel| panel.read(cx).active_chat(cx))
        .map(|chat| chat.read(cx).session().clone())
}

pub(crate) fn focused_provider(window: &Window, cx: &App) -> Option<AgentProfileId> {
    let multi = window.root::<MultiWorkspace>().flatten()?;
    let workspace = multi.read(cx).workspace().clone();
    focused_session(workspace.read(cx), cx).map(|session| session.read(cx).kind().clone())
}

pub(crate) fn with_workspace(
    window: &mut Window,
    cx: &mut App,
    action: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let Some(multi) = window.root::<MultiWorkspace>().flatten() else {
        return;
    };
    let workspace = multi.read(cx).workspace().clone();
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| action(workspace, window, cx));
    });
}

fn cycle_session(workspace: &mut Workspace, step: isize, window: &mut Window, cx: &mut App) {
    let Some(directory) = agent_spi::session_directory(cx) else {
        return;
    };
    let api = directory.read(cx).0.clone();
    let sessions = api.sessions(cx);
    if sessions.is_empty() {
        return;
    }
    let current =
        focused_session(workspace, cx).map(|session| session.read(cx).metadata().id.clone());
    let index = current
        .as_deref()
        .and_then(|id| {
            sessions
                .iter()
                .position(|summary| summary.handle.0.as_ref() == id)
        })
        .unwrap_or(0);
    let len = sessions.len() as isize;
    let next = (index as isize + step).rem_euclid(len) as usize;
    let handle = sessions[next].handle.clone();
    api.focus(agent_spi::SessionTarget::Session(handle), window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_panel::tests::{new_session, panel_open, setup};
    use gpui::TestAppContext;
    use std::rc::Rc;
    use workspace::center_layer::{CenterLayerSpec, register_center_layer};

    #[gpui::test]
    async fn toggle_orbit_shows_a_chat_that_a_center_layer_covers(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let _registration = cx.update(|_, cx| {
            register_center_layer(
                cx,
                CenterLayerSpec {
                    id: "studio".into(),
                    label: "Studio".into(),
                    order: 0,
                    build: Rc::new(|_, _, cx| cx.new(|_| gpui::Empty).into()),
                    status: None,
                },
            )
        });
        // Orbit has nothing to open without a chat in its dock.
        let session = new_session(&setup, cx);
        setup.workspace.update_in(cx, |workspace, window, cx| {
            crate::chats::open_chat(workspace, session, window, cx);
        });
        cx.run_until_parked();
        setup.workspace.update_in(cx, |workspace, window, cx| {
            let chat = workspace.items_of_type::<crate::ChatView>(cx).next();
            let chat = chat.expect("a chat tab");
            crate::chat_panel::move_chat_to_panel(workspace, chat, window, cx);
        });
        cx.run_until_parked();

        // Whether the chat is open and Studio is up beforehand, and whether it is open after.
        for (open, covered, open_after) in [
            (false, false, true),
            (true, false, false),
            (false, true, true),
            (true, true, true),
        ] {
            setup.workspace.update_in(cx, |workspace, window, cx| {
                if open {
                    workspace.open_panel::<crate::ChatPanel>(window, cx);
                } else {
                    workspace.close_panel::<crate::ChatPanel>(window, cx);
                }
                let layer = covered.then(|| "studio".into());
                workspace.show_center_layer(layer, window, cx);
            });
            cx.run_until_parked();
            setup.workspace.update_in(cx, toggle_orbit);
            cx.run_until_parked();
            assert_eq!(panel_open(&setup, cx), open_after, "{open} {covered}");
            setup.workspace.read_with(cx, |workspace, _| {
                assert_eq!(workspace.shown_center_layer(), None, "{open} {covered}");
            });
        }
    }
}
