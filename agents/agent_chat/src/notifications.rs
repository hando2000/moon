use crate::{
    AgentChatSettings,
    agent_panel::open_chat,
    session::{AgentStore, StoreEvent},
};
use gpui::{App, AppContext as _, Entity, Global, SystemNotification, TaskExt as _, WindowHandle};
use settings::Settings as _;
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sound {
    Done,
    Input,
    Error,
}

impl Sound {
    fn asset(self) -> &'static str {
        match self {
            Sound::Done => "sounds/agent_done.wav",
            Sound::Input => "sounds/agent_input.wav",
            Sound::Error => "sounds/agent_error.wav",
        }
    }
}

fn play(sound: Sound, cx: &mut App) {
    let Some(bytes) = cx.asset_source().load(sound.asset()).log_err().flatten() else {
        return;
    };
    #[cfg(target_os = "macos")]
    {
        if !moon_audio::play_bytes(&bytes) {
            log::debug!("cannot play notification sound");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let bytes = bytes.into_owned();
    #[cfg(not(target_os = "macos"))]
    cx.background_spawn(async move {
        let path = std::env::temp_dir().join(format!(
            "moon-agent-sound-{}-{:?}.wav",
            std::process::id(),
            sound
        ));
        if let Err(error) = std::fs::write(&path, &bytes) {
            log::debug!("cannot stage notification sound: {error}");
            return;
        }
        if let Err(error) = run_player(&path).await {
            log::debug!("cannot play notification sound: {error}");
        }
    })
    .detach();
}

#[cfg(target_os = "windows")]
async fn run_player(path: &std::path::Path) -> anyhow::Result<()> {
    util::command::new_command("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(New-Object Media.SoundPlayer $env:MOON_SOUND_PATH).PlaySync()",
        ])
        .env("MOON_SOUND_PATH", path)
        .status()
        .await?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
async fn run_player(path: &std::path::Path) -> anyhow::Result<()> {
    let players: &[(&str, &[&str])] = &[
        ("paplay", &[]),
        ("pw-play", &[]),
        ("aplay", &["-q"]),
        ("ffplay", &["-nodisp", "-autoexit", "-loglevel", "quiet"]),
    ];
    for (program, args) in players {
        let status = util::command::new_command(program)
            .args(*args)
            .arg(path)
            .status()
            .await;
        if status.is_ok_and(|status| status.success()) {
            return Ok(());
        }
    }
    anyhow::bail!("no audio player found")
}

fn approval_tag(session: &str, tool_use_id: &str) -> String {
    format!(
        "moon-approval:{}",
        serde_json::json!([session, tool_use_id])
    )
}

fn approval_target(tag: &str) -> Option<agent_spi::SessionTarget> {
    let payload = tag.strip_prefix("moon-approval:")?;
    let [session, tool_use_id]: [String; 2] = serde_json::from_str(payload).ok()?;
    Some(agent_spi::SessionTarget::ToolRow {
        session: agent_spi::SessionHandle(session.into()),
        tool_use_id,
    })
}

struct ApprovalState(Entity<moon_notify::ApprovalReminders>);

impl Global for ApprovalState {}

pub fn approval_requested(
    session: agent_spi::SessionHandle,
    provider_name: String,
    tool_use_id: String,
    cx: &mut App,
) {
    let key = approval_tag(&session.0, &tool_use_id);
    if !cx.has_global::<ApprovalState>() {
        let reminders = cx.new(|_| moon_notify::ApprovalReminders::default());
        cx.set_global(ApprovalState(reminders));
    }
    let reminders = cx.global::<ApprovalState>().0.clone();
    show_approval(&key, &provider_name, cx);
    reminders.update(cx, |reminders, cx| {
        let reminder_key = key.clone();
        reminders.requested(key, cx, move |cx| {
            if cx.active_window().is_none() {
                show_approval(&reminder_key, &provider_name, cx);
            }
        });
    });
}

pub fn approval_resolved(session: agent_spi::SessionHandle, tool_use_id: String, cx: &mut App) {
    let key = approval_tag(&session.0, &tool_use_id);
    if let Some(state) = cx.try_global::<ApprovalState>() {
        let reminders = state.0.clone();
        reminders.update(cx, |reminders, _| reminders.resolved(&key));
    }
}

fn approval_notice(key: &str, provider_name: &str) -> moon_notify::Notice {
    let target = match approval_target(key) {
        Some(agent_spi::SessionTarget::ToolRow {
            session,
            tool_use_id,
        }) => Some(moon_notify::NoticeTarget::Session {
            session_id: session.0,
            tool_use_id: Some(tool_use_id.into()),
        }),
        _ => None,
    };
    moon_notify::Notice {
        source: moon_notify::NoticeSource::Moon,
        kind: moon_notify::NoticeKind::AgentNeedsYou,
        title: provider_name.to_owned().into(),
        body: Some("Waiting for permission".into()),
        actions: Default::default(),
        dedupe_key: Some(key.to_owned().into()),
        target,
        created_at: std::time::Instant::now(),
    }
}

fn route_context(session_id: &str, cx: &App) -> moon_notify::RouteContext {
    let active = cx.active_window();
    let visible = active
        .and_then(|window| window.downcast::<MultiWorkspace>())
        .and_then(|window| window.read(cx).ok())
        .and_then(|multi| {
            let workspace = multi.workspace().read(cx);
            crate::chat_panel::visible_chat(workspace, cx).or_else(|| {
                workspace
                    .active_item(cx)
                    .and_then(|item| item.downcast::<crate::chat_view::ChatView>())
            })
        })
        .is_some_and(|view| view.read(cx).session().read(cx).metadata().id == session_id);
    moon_notify::RouteContext {
        app_focused: active.is_some(),
        orbit_visible: visible,
        session_visible: visible,
        run_duration: None,
    }
}

fn show_approval(key: &str, provider_name: &str, cx: &mut App) {
    use moon_notify::ChannelRouter as _;
    let notice = approval_notice(key, provider_name);
    let session_id = match approval_target(key) {
        Some(agent_spi::SessionTarget::ToolRow { session, .. }) => session.0,
        _ => return,
    };
    let context = route_context(&session_id, cx);
    let route = moon_notify::DefaultChannelRouter.route(&notice, &context);
    if route.channels.contains(&moon_notify::Channel::System) {
        cx.show_system_notification(SystemNotification {
            tag: key.to_owned().into(),
            title: notice.title.clone(),
            body: "Waiting for permission".into(),
            actions: Vec::new(),
        });
    }
    let hub = moon_notify::ensure_global_hub(cx);
    hub.update(cx, |hub, cx| {
        hub.post(notice, context, cx);
    });
}

pub(crate) fn watch(store: &Entity<AgentStore>, cx: &mut App) {
    cx.on_system_notification_response({
        let store = store.clone();
        move |response, cx| {
            if let Some(target) = approval_target(response.tag.as_ref()) {
                let session_id = match &target {
                    agent_spi::SessionTarget::ToolRow { session, .. } => Some(session.0.as_ref()),
                    _ => None,
                };
                let project_root = session_id.and_then(|session_id| {
                    store
                        .read(cx)
                        .sessions_metadata()
                        .find(|metadata| metadata.id == session_id)
                        .map(|metadata| metadata.project_root().to_path_buf())
                });
                let destination = cx
                    .windows()
                    .into_iter()
                    .filter_map(|window| window.downcast::<MultiWorkspace>())
                    .find_map(|handle| {
                        let root = project_root.as_ref()?;
                        let multi = handle.read(cx).ok()?;
                        let workspace = multi.workspaces().find(|workspace| {
                            workspace
                                .read(cx)
                                .project()
                                .read(cx)
                                .visible_worktrees(cx)
                                .any(|worktree| worktree.read(cx).abs_path().as_ref() == root)
                        })?;
                        Some((handle, workspace.clone()))
                    });
                if let Some(directory) = agent_spi::session_directory(cx)
                    && let Some((handle, workspace)) = destination
                {
                    let implementation = directory.read(cx).0.clone();
                    handle
                        .update(cx, |multi, window, cx| {
                            window.activate_window();
                            multi.activate(workspace, None, window, cx);
                            implementation.focus(target, window, cx);
                        })
                        .log_err();
                }
            } else {
                open_chat_from_notification(&store, response.tag.as_ref(), cx);
            }
        }
    });
    cx.subscribe(store, |store, event, cx| {
        let (id, sound, status) = match event {
            StoreEvent::SessionFinished { id, errored: false } => {
                (id.clone(), Sound::Done, ui_text::text!("Run finished"))
            }
            StoreEvent::SessionFinished { id, errored: true } => {
                (id.clone(), Sound::Error, ui_text::text!("Run failed"))
            }
            StoreEvent::SessionNeedsInput { id } => (
                id.clone(),
                Sound::Input,
                ui_text::text!("Waiting on your input"),
            ),
        };
        let Some(metadata) = store
            .read(cx)
            .sessions_metadata()
            .find(|metadata| metadata.id == id)
            .cloned()
        else {
            return;
        };
        if metadata.side_chat {
            return;
        }
        let settings = AgentChatSettings::get_global(cx).clone();
        if !settings.enabled {
            return;
        }
        let moon_active = cx.active_window().is_some();
        if settings.notify_only_in_background && moon_active {
            return;
        }
        let play_sound = match sound {
            Sound::Done => settings.sound_when_done,
            Sound::Input => settings.sound_when_needs_input,
            Sound::Error => settings.sound_on_error,
        };
        let mut context = route_context(&id, cx);
        context.run_duration = store
            .read(cx)
            .loaded_session(&id)
            .and_then(|session| session.read(cx).last_run_started())
            .map(|started| started.elapsed());
        if play_sound
            && (!context.app_focused
                || context
                    .run_duration
                    .is_some_and(|duration| duration > std::time::Duration::from_secs(20)))
        {
            play(sound, cx);
        }
        if settings.notifications {
            use moon_notify::ChannelRouter as _;
            let title = crate::session::display_title(&metadata.title);
            let notice = moon_notify::Notice {
                source: moon_notify::NoticeSource::Moon,
                kind: match sound {
                    Sound::Done => moon_notify::NoticeKind::AgentDone,
                    Sound::Input => moon_notify::NoticeKind::AgentNeedsYou,
                    Sound::Error => moon_notify::NoticeKind::AgentError,
                },
                title: title.clone(),
                body: Some(status.clone()),
                actions: Default::default(),
                dedupe_key: None,
                target: Some(moon_notify::NoticeTarget::Session {
                    session_id: id.clone().into(),
                    tool_use_id: None,
                }),
                created_at: std::time::Instant::now(),
            };
            let route = moon_notify::DefaultChannelRouter.route(&notice, &context);
            if route.channels.contains(&moon_notify::Channel::System) {
                cx.show_system_notification(SystemNotification {
                    tag: id.into(),
                    title,
                    body: status,
                    actions: Vec::new(),
                });
            }
            moon_notify::ensure_global_hub(cx).update(cx, |hub, cx| {
                hub.post(notice, context, cx);
            });
        }
    })
    .detach();
}

fn open_chat_from_notification(store: &Entity<AgentStore>, chat_id: &str, cx: &mut App) {
    let Some(project_root) = store
        .read(cx)
        .sessions_metadata()
        .find(|metadata| metadata.id == chat_id)
        .map(|metadata| metadata.project_root().to_path_buf())
    else {
        return;
    };
    let has_root = |workspace: &Entity<Workspace>, cx: &App| {
        workspace
            .read(cx)
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .any(|worktree| worktree.read(cx).abs_path().as_ref() == project_root)
    };
    let windows: Vec<WindowHandle<MultiWorkspace>> = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect();
    let target = windows
        .iter()
        .find_map(|handle| {
            let multi = handle.read(cx).ok()?;
            let workspace = multi
                .workspaces()
                .find(|workspace| has_root(workspace, cx))?;
            Some((*handle, Some(workspace.clone())))
        })
        .or_else(|| windows.first().map(|handle| (*handle, None)));
    let Some((target, workspace)) = target else {
        return;
    };
    let opening = store.update(cx, |store, cx| store.open_session(chat_id, cx));
    cx.spawn(async move |cx| {
        let session = opening.await?;
        target.update(cx, |multi, window, cx| {
            window.activate_window();
            if let Some(workspace) = workspace
                && multi.workspaces().any(|held| *held == workspace)
            {
                multi.activate(workspace, None, window, cx);
            }
            multi.workspace().update(cx, |workspace, cx| {
                open_chat(workspace, session, window, cx)
            });
        })
    })
    .detach_and_log_err(cx);
}

#[cfg(test)]
mod approval_tests {
    use super::*;

    #[gpui::test]
    fn approval_request_posts_system_notification_when_unfocused(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_app_identity("com.moon.test", "Moon");
            approval_requested(
                agent_spi::SessionHandle("session".into()),
                "Codex".into(),
                "tool".into(),
                cx,
            );
        });
        let notifications = cx.shown_system_notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].title.as_ref(), "Codex");
        assert_eq!(
            approval_target(notifications[0].tag.as_ref()),
            Some(agent_spi::SessionTarget::ToolRow {
                session: agent_spi::SessionHandle("session".into()),
                tool_use_id: "tool".into(),
            })
        );
        cx.update(|cx| {
            approval_resolved(
                agent_spi::SessionHandle("session".into()),
                "tool".into(),
                cx,
            )
        });
    }

    #[test]
    fn approval_notice_contains_provider_and_tool_target() {
        let notice = approval_notice("moon-approval:[\"session\",\"tool\"]", "Codex");
        assert_eq!(notice.title.as_ref(), "Codex");
        assert_eq!(notice.kind, moon_notify::NoticeKind::AgentNeedsYou);
        assert_eq!(
            notice.target,
            Some(moon_notify::NoticeTarget::Session {
                session_id: "session".into(),
                tool_use_id: Some("tool".into()),
            })
        );
    }

    #[test]
    fn approval_notification_preserves_session_and_tool_identifiers() {
        let tag = approval_tag("session:one", "tool:two");
        assert_eq!(
            approval_target(&tag),
            Some(agent_spi::SessionTarget::ToolRow {
                session: agent_spi::SessionHandle("session:one".into()),
                tool_use_id: "tool:two".to_string(),
            })
        );
        assert_eq!(approval_target("ordinary-session"), None);
    }
}
