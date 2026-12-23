use crate::{
    AgentChatSettings, ContinueSavedChat, NewAgentChat, ToggleFocus,
    chat_view::{ChatView, current_branch},
    session::{AgentSession, AgentStore},
};
use agent_harness::AgentProfileId;
use anyhow::Result;
use collections::HashSet;
use gpui::{Action, App, Context, Entity, Hsla, Styled, Svg, Window, px, svg};
use project::Project;
use settings::Settings as _;
use std::path::{Path, PathBuf};
use ui::{IconName, prelude::*};
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

struct AgentChatToast;

pub fn init(cx: &mut App) {
    workspace::register_serializable_item::<ChatView>(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace
            .register_action(|workspace, _: &ToggleFocus, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::history::toggle(workspace, window, cx);
                }
            })
            .register_action(|workspace, action: &NewAgentChat, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat(workspace, action.profile_id.clone(), window, cx);
                }
            })
            .register_action(|workspace, _: &ContinueSavedChat, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::history::open(workspace, window, cx);
                }
            });
    })
    .detach();
}

pub(crate) fn agent_chat_enabled(cx: &App) -> bool {
    AgentChatSettings::get_global(cx).enabled
}

pub(crate) fn open_agent_chat_settings(window: &mut Window, cx: &mut App) {
    if let Some(action) = agent_chat_settings_action(cx).log_err() {
        window.dispatch_action(action, cx);
    }
}

pub(crate) fn agent_chat_settings_action(cx: &App) -> Result<Box<dyn Action>> {
    Ok(cx.build_action(
        "moon::OpenSettingsPage",
        Some(serde_json::json!({ "page": "Agent Chat", "target": "user" })),
    )?)
}

pub(crate) fn chat_roots(project: &Entity<Project>, cx: &App) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = project
        .read(cx)
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .collect();
    if roots.is_empty() {
        vec![paths::home_dir().clone()]
    } else {
        roots
    }
}

pub(crate) fn store_for(workspace: &Workspace, cx: &mut App) -> Entity<AgentStore> {
    AgentStore::global(workspace.app_state().languages.clone(), cx)
}

fn new_chat(
    workspace: &mut Workspace,
    kind: AgentProfileId,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let session =
        empty_chat(workspace, &kind, cx).or_else(|| create_session(workspace, kind, window, cx));
    if let Some(session) = session {
        open_chat(workspace, session, window, cx);
    }
}

pub(crate) fn ensure_agent_trusted(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    let worktrees = workspace.project().read(cx).worktree_store();
    if project::trusted_worktrees::TrustedWorktrees::agents_allowed(&worktrees, cx) {
        return true;
    }
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<AgentChatToast>(),
            ui_text::text!("Agents are paused in Restricted mode").to_string(),
        )
        .autohide(),
        cx,
    );
    workspace.show_worktree_trust_security_modal(false, window, cx);
    false
}

pub(crate) fn create_session(
    workspace: &mut Workspace,
    kind: AgentProfileId,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Entity<AgentSession>> {
    let project = workspace.project().clone();
    if !ensure_agent_trusted(workspace, window, cx) {
        return None;
    }
    if project.read(cx).is_via_remote_server() {
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<AgentChatToast>(),
                ui_text::text!("Agent chats only work in local projects for now.").to_string(),
            )
            .autohide(),
            cx,
        );
        return None;
    }
    let cwd = chat_roots(&project, cx)
        .into_iter()
        .next()
        .unwrap_or_else(|| paths::home_dir().clone());
    let branch = current_branch(&project, cx);
    let store = store_for(workspace, cx);
    Some(store.update(cx, |store, cx| {
        let session = store.create_session_in(kind, cwd, None, branch, cx);
        session.update(cx, |session, _| session.bind_native_project(&project));
        session
    }))
}

pub(crate) fn chat_view_for(
    workspace: &Workspace,
    session: &Entity<AgentSession>,
    cx: &App,
) -> Option<Entity<ChatView>> {
    workspace
        .items_of_type::<ChatView>(cx)
        .find(|view| {
            let view = view.read(cx);
            view.session() == session && !view.is_subagent()
        })
        .or_else(|| crate::chat_panel::docked_chat_for(workspace, session, cx))
}

/// The open chat with `kind` that has nothing in it yet. One is enough, so it is used again.
pub(crate) fn empty_chat(
    workspace: &Workspace,
    kind: &AgentProfileId,
    cx: &App,
) -> Option<Entity<AgentSession>> {
    open_chats(workspace, cx).into_iter().find(|session| {
        let session = session.read(cx);
        session.kind() == kind && session.entries().is_empty() && !session.is_working()
    })
}

fn open_chats(workspace: &Workspace, cx: &App) -> Vec<Entity<AgentSession>> {
    let docked = workspace
        .panel::<crate::ChatPanel>(cx)
        .map(|panel| panel.read(cx).pane().read(cx).items_of_type::<ChatView>());
    workspace
        .items_of_type::<ChatView>(cx)
        .chain(docked.into_iter().flatten())
        .filter(|view| !view.read(cx).is_subagent())
        .map(|view| view.read(cx).session().clone())
        .collect()
}

pub(crate) fn open_chat_ids(workspace: &Workspace, cx: &App) -> HashSet<String> {
    open_chats(workspace, cx)
        .iter()
        .map(|session| session.read(cx).metadata().id.clone())
        .collect()
}

pub(crate) fn open_chat_by_id(
    workspace: &mut Workspace,
    id: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let opening = store_for(workspace, cx).update(cx, |store, cx| store.open_session(&id, cx));
    cx.spawn_in(window, async move |workspace, cx| {
        let session = opening.await?;
        workspace.update_in(cx, |workspace, window, cx| {
            open_chat(workspace, session, window, cx)
        })
    })
    .detach_and_log_err(cx);
}

pub(crate) fn open_chat(
    workspace: &mut Workspace,
    session: Entity<AgentSession>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !agent_chat_enabled(cx) {
        return;
    }
    let kind = session.read(cx).kind().clone();
    let store = store_for(workspace, cx);
    store.update(cx, |store, cx| store.update_agent_if_due(&kind, cx));
    if crate::chat_panel::should_open_in_panel(workspace, cx) {
        crate::chat_panel::show_chat_in_panel(workspace, session, store, window, cx);
        return;
    }
    if let Some(view) = chat_view_for(workspace, &session, cx) {
        if view.read(cx).is_docked() {
            crate::chat_panel::reveal_chat(workspace, &view, window, cx);
        } else {
            workspace.activate_item(&view, true, true, window, cx);
        }
        return;
    }
    let project = workspace.project().clone();
    let weak_workspace = cx.entity().downgrade();
    let view = cx.new(|cx| ChatView::new(session, store, project, weak_workspace, window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

pub(crate) fn glyph(icon: IconName, size: f32, color: Hsla) -> Svg {
    svg()
        .path(icon.path())
        .size(px(size))
        .flex_none()
        .text_color(color)
}

pub(crate) fn project_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub(crate) fn format_time_ago(then: i64, now: i64) -> String {
    let minutes = (now - then).max(0) / 60;
    if minutes < 1 {
        return ui_text::text!("now").to_string();
    }
    if minutes < 60 {
        return ui_text::text!("{count}m", count = minutes).to_string();
    }
    let hours = minutes / 60;
    if hours < 24 {
        return ui_text::text!("{count}h", count = hours).to_string();
    }
    let days = hours / 24;
    if days < 7 {
        return ui_text::text!("{count}d", count = days).to_string();
    }
    if days < 30 {
        return ui_text::text!("{count}w", count = days / 7).to_string();
    }
    if days < 365 {
        return ui_text::text!("{count}mo", count = days / 30).to_string();
    }
    ui_text::text!("{count}y", count = days / 365).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn agent_chat_settings_page_action_parses(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let action = agent_chat_settings_action(cx).expect("Agent Chat settings action");
            assert_eq!(action.name(), "moon::OpenSettingsPage");
        });
    }

    #[test]
    fn time_ago_uses_compact_units() {
        assert_eq!(format_time_ago(1_000, 1_030), "now");
        assert_eq!(format_time_ago(0, 17 * 60), "17m");
        assert_eq!(format_time_ago(0, 5 * 3_600), "5h");
        assert_eq!(format_time_ago(0, 3 * 86_400), "3d");
        assert_eq!(format_time_ago(0, 14 * 86_400), "2w");
        assert_eq!(format_time_ago(0, 90 * 86_400), "3mo");
        assert_eq!(format_time_ago(0, 800 * 86_400), "2y");
        assert_eq!(format_time_ago(100, 0), "now");
    }

    #[test]
    fn time_ago_never_shows_zero_units() {
        const MINUTE: i64 = 60;
        const HOUR: i64 = 60 * MINUTE;
        const DAY: i64 = 24 * HOUR;
        let cases = [
            (59, "now"),
            (60, "1m"),
            (59 * MINUTE, "59m"),
            (60 * MINUTE, "1h"),
            (23 * HOUR, "23h"),
            (24 * HOUR, "1d"),
            (6 * DAY, "6d"),
            (7 * DAY, "1w"),
            (29 * DAY, "4w"),
            (30 * DAY, "1mo"),
            (359 * DAY, "11mo"),
            (360 * DAY, "12mo"),
            (364 * DAY, "12mo"),
            (365 * DAY, "1y"),
        ];
        for (elapsed, expected) in cases {
            assert_eq!(format_time_ago(0, elapsed), expected, "elapsed {elapsed}s");
        }
    }

    #[gpui::test]
    async fn restricted_project_does_not_create_agent_session(cx: &mut gpui::TestAppContext) {
        use project::trusted_worktrees::{self, PathTrust, TrustedWorktrees};

        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
            trusted_worktrees::init(Default::default(), cx);
        });
        let fs = project::FakeFs::new(cx.executor());
        fs.insert_tree(
            std::path::Path::new("/restricted"),
            serde_json::json!({ "AGENTS.md": "rules" }),
        )
        .await;
        let project = Project::test(fs, ["/restricted".as_ref()], cx).await;
        let worktrees = project.read_with(cx, |project, _| project.worktree_store());
        let worktree_id = worktrees.read_with(cx, |store, cx| {
            store
                .visible_worktrees(cx)
                .next()
                .expect("worktree")
                .read(cx)
                .id()
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            let store = store_for(workspace, cx);
            let count = store.read(cx).sessions_metadata().count();
            assert!(
                create_session(
                    workspace,
                    plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
                    window,
                    cx
                )
                .is_none()
            );
            assert_eq!(store.read(cx).sessions_metadata().count(), count);
        });
        cx.update(|_, cx| {
            TrustedWorktrees::try_get_global(cx)
                .expect("trust store")
                .update(cx, |store, cx| {
                    store.trust(
                        &worktrees,
                        HashSet::from_iter([PathTrust::Worktree(worktree_id)]),
                        cx,
                    );
                });
        });
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(
                create_session(
                    workspace,
                    plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
                    window,
                    cx
                )
                .is_some()
            );
        });
    }
}
