use std::time::Duration;

use crate::{
    AgentChatSettings,
    agent_panel::open_chat,
    session::{AgentStore, StoreEvent},
};
use gpui::{
    App, AppContext as _, Entity, Global, SharedString, SystemNotification, TaskExt as _,
    WindowHandle,
};
use settings::{Settings as _, SettingsStore};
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

struct AudioPolicy {
    mode: moon_audio::SoundPolicy,
    long_run_seconds: u32,
}

fn audio_policy(cx: &App) -> AudioPolicy {
    let Some(store) = cx.try_global::<SettingsStore>() else {
        return AudioPolicy {
            mode: moon_audio::SoundPolicy::AgentOnly,
            long_run_seconds: 20,
        };
    };
    // default.json always includes sound.policy, so the merged document cannot
    // tell that default from a choice the user wrote. The raw user file can.
    audio_policy_from_content(
        store.merged_settings(),
        user_declared_sound_policy(store.user_settings_text()),
    )
}

fn user_declared_sound_policy(text: Option<&str>) -> bool {
    let Some(text) = text else {
        return false;
    };
    let Ok(value) = settings::parse_json_with_comments::<serde_json::Value>(text) else {
        return false;
    };
    value
        .get("sound")
        .and_then(|sound| sound.get("policy"))
        .is_some_and(serde_json::Value::is_string)
}

fn audio_policy_from_content(
    content: &settings::SettingsContent,
    user_declared_policy: bool,
) -> AudioPolicy {
    let long_run_seconds = content
        .namespace::<settings::SoundSettingsContent>()
        .and_then(|sound| sound.long_run_seconds)
        .unwrap_or(20);
    if user_declared_policy {
        let mode = match content
            .namespace::<settings::SoundSettingsContent>()
            .and_then(|sound| sound.policy.clone())
            .unwrap_or(settings::SoundPolicy::AgentOnly)
        {
            settings::SoundPolicy::Off => moon_audio::SoundPolicy::Off,
            settings::SoundPolicy::AgentOnly => moon_audio::SoundPolicy::AgentOnly,
            settings::SoundPolicy::All => moon_audio::SoundPolicy::All,
        };
        return AudioPolicy {
            mode,
            long_run_seconds,
        };
    }
    let legacy = content.namespace::<crate::agent_chat_settings::AgentChatSettingsContent>();
    let all_off = legacy.is_some_and(|legacy| {
        legacy.sound_when_done == Some(false)
            && legacy.sound_when_needs_input == Some(false)
            && legacy.sound_on_error == Some(false)
    });
    AudioPolicy {
        mode: if all_off {
            moon_audio::SoundPolicy::Off
        } else {
            moon_audio::SoundPolicy::AgentOnly
        },
        long_run_seconds,
    }
}

fn audible(
    kind: moon_notify::NoticeKind,
    context: &moon_notify::RouteContext,
    cx: &App,
) -> Option<Sound> {
    let base = match kind {
        moon_notify::NoticeKind::AgentNeedsYou => Sound::Input,
        moon_notify::NoticeKind::AgentDone => Sound::Done,
        moon_notify::NoticeKind::AgentError => Sound::Error,
        _ => return None,
    };
    let policy = audio_policy(cx);
    match policy.mode {
        moon_audio::SoundPolicy::Off => None,
        moon_audio::SoundPolicy::All => Some(base),
        moon_audio::SoundPolicy::AgentOnly => {
            let threshold = Duration::from_secs(u64::from(policy.long_run_seconds));
            if !context.app_focused
                || context
                    .run_duration
                    .is_some_and(|duration| duration > threshold)
            {
                Some(base)
            } else {
                None
            }
        }
    }
}

fn show_system_channel(
    channels: &[moon_notify::Channel],
    context: &moon_notify::RouteContext,
    cx: &App,
) -> bool {
    if !channels.contains(&moon_notify::Channel::System) {
        return false;
    }
    let system_allowed = cx
        .try_global::<SettingsStore>()
        .and_then(|store| {
            store
                .merged_settings()
                .namespace::<settings::NotificationSettingsContent>()
                .and_then(|settings| settings.system_when_inactive)
        })
        .unwrap_or(true);
    if !system_allowed {
        return false;
    }
    if AgentChatSettings::get_global(cx).notify_only_in_background && context.app_focused {
        return false;
    }
    true
}

fn reminder_delay(cx: &App) -> Option<Duration> {
    if user_disabled_reminder(cx) {
        return None;
    }
    let minutes = AgentChatSettings::get_global(cx)
        .approval_reminder_minutes
        .unwrap_or(10);
    Some(Duration::from_secs(u64::from(minutes) * 60))
}

fn user_disabled_reminder(cx: &App) -> bool {
    let Some(text) = cx
        .try_global::<SettingsStore>()
        .and_then(|store| store.user_settings_text())
    else {
        return false;
    };
    let Ok(value) = settings::parse_json_with_comments::<serde_json::Value>(text) else {
        return false;
    };
    value
        .get("agent_chat")
        .and_then(|agent_chat| agent_chat.get("approval_reminder_minutes"))
        .is_some_and(serde_json::Value::is_null)
}

#[cfg(test)]
thread_local! {
    static PLAYED: std::cell::RefCell<Vec<Sound>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn take_played() -> Vec<Sound> {
    PLAYED.with(|played| std::mem::take(&mut *played.borrow_mut()))
}

fn play(sound: Sound, cx: &mut App) {
    #[cfg(test)]
    PLAYED.with(|played| played.borrow_mut().push(sound));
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

pub(crate) fn approval_tag(session: &str, tool_use_id: &str) -> String {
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
    let Some(delay) = reminder_delay(cx) else {
        return;
    };
    reminders.update(cx, |reminders, cx| {
        let reminder_key = key.clone();
        reminders.requested(key, delay, cx, move |cx| {
            if cx.active_window().is_none() {
                show_approval(&reminder_key, &provider_name, cx);
            }
        });
    });
}

pub fn approval_resolved(session: agent_spi::SessionHandle, tool_use_id: String, cx: &mut App) {
    let key = approval_tag(&session.0, &tool_use_id);
    cx.dismiss_system_notification(&key);
    let hub = moon_notify::ensure_global_hub(cx);
    hub.update(cx, |hub, cx| {
        let id = hub
            .visible_notices()
            .into_iter()
            .find(|entry| entry.notice.dedupe_key.as_deref() == Some(key.as_str()))
            .map(|entry| entry.id);
        if let Some(id) = id {
            hub.dismiss(id, cx);
        }
    });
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
    let mut notice = approval_notice(key, provider_name);
    let session_id = match approval_target(key) {
        Some(agent_spi::SessionTarget::ToolRow {
            session,
            tool_use_id,
        }) => {
            crate::session::approval::decorate(&mut notice, &session.0, &tool_use_id, cx);
            session.0
        }
        _ => return,
    };
    let mut context = route_context(&session_id, cx);
    context.run_duration = AgentStore::try_global(cx)
        .and_then(|store| store.read(cx).loaded_session(&session_id))
        .and_then(|session| session.read(cx).last_run_started())
        .map(|started| started.elapsed());
    let route = moon_notify::DefaultChannelRouter.route(&notice, &context);
    if audible(notice.kind, &context, cx).is_some() {
        play(Sound::Input, cx);
    }
    if show_system_channel(route.channels.as_slice(), &context, cx) {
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

fn present_agent_notice(
    id: &str,
    title: SharedString,
    body: SharedString,
    kind: moon_notify::NoticeKind,
    context: moon_notify::RouteContext,
    cx: &mut App,
) {
    use moon_notify::ChannelRouter as _;
    let notice = moon_notify::Notice {
        source: moon_notify::NoticeSource::Moon,
        kind,
        title: title.clone(),
        body: Some(body.clone()),
        actions: Default::default(),
        dedupe_key: None,
        target: Some(moon_notify::NoticeTarget::Session {
            session_id: id.into(),
            tool_use_id: None,
        }),
        created_at: std::time::Instant::now(),
    };
    let route = moon_notify::DefaultChannelRouter.route(&notice, &context);
    if let Some(sound) = audible(kind, &context, cx) {
        play(sound, cx);
    }
    if show_system_channel(route.channels.as_slice(), &context, cx) {
        cx.show_system_notification(SystemNotification {
            tag: id.to_owned().into(),
            title,
            body,
            actions: Vec::new(),
        });
    }
    moon_notify::ensure_global_hub(cx).update(cx, |hub, cx| {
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
        if !AgentChatSettings::get_global(cx).enabled {
            return;
        }
        let mut context = route_context(&id, cx);
        context.run_duration = store
            .read(cx)
            .loaded_session(&id)
            .and_then(|session| session.read(cx).last_run_started())
            .map(|started| started.elapsed());
        let kind = match sound {
            Sound::Done => moon_notify::NoticeKind::AgentDone,
            Sound::Input => moon_notify::NoticeKind::AgentNeedsYou,
            Sound::Error => moon_notify::NoticeKind::AgentError,
        };
        present_agent_notice(
            &id,
            crate::session::display_title(&metadata.title),
            status,
            kind,
            context,
            cx,
        );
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
    use gpui::UpdateGlobal as _;

    use super::*;

    #[gpui::test]
    fn approval_request_posts_system_notification_when_unfocused(cx: &mut gpui::TestAppContext) {
        take_played();
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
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
        assert_eq!(take_played(), vec![Sound::Input]);
        assert_eq!(
            cx.dismissed_system_notifications(),
            vec![SharedString::from(approval_tag("session", "tool"))]
        );
    }

    fn install_settings(cx: &mut gpui::TestAppContext) {
        take_played();
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            cx.set_app_identity("com.moon.test", "Moon");
        });
    }

    #[gpui::test]
    fn focused_hidden_session_agent_done_toasts_and_long_run_plays_once(
        cx: &mut gpui::TestAppContext,
    ) {
        install_settings(cx);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            window.activate_window();
            let mut context = route_context("session", cx);
            assert!(context.app_focused);
            assert!(!context.session_visible);
            context.run_duration = Some(Duration::from_secs(21));
            present_agent_notice(
                "session",
                "Agent".into(),
                "Run finished".into(),
                moon_notify::NoticeKind::AgentDone,
                context,
                cx,
            );
            let hub = moon_notify::try_global_hub(cx).expect("hub");
            let visible = hub.read(cx).visible_notices();
            assert_eq!(visible.len(), 1);
            assert_eq!(visible[0].notice.kind, moon_notify::NoticeKind::AgentDone);
        });
        assert!(window.shown_system_notifications().is_empty());
        assert_eq!(take_played(), vec![Sound::Done]);
    }

    #[gpui::test]
    fn configured_long_run_suppresses_sound_while_focused(cx: &mut gpui::TestAppContext) {
        install_settings(cx);
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .namespace_mut::<settings::SoundSettingsContent>()
                        .long_run_seconds = Some(30);
                });
            });
        });
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            window.activate_window();
            let mut context = route_context("session", cx);
            assert!(context.app_focused);
            context.run_duration = Some(Duration::from_secs(21));
            present_agent_notice(
                "session",
                "Agent".into(),
                "Run finished".into(),
                moon_notify::NoticeKind::AgentDone,
                context,
                cx,
            );
        });
        assert!(take_played().is_empty());
    }

    #[gpui::test]
    fn sound_policy_off_does_not_play(cx: &mut gpui::TestAppContext) {
        install_settings(cx);
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .namespace_mut::<settings::SoundSettingsContent>()
                        .policy = Some(settings::SoundPolicy::Off);
                });
            });
            let context = route_context("session", cx);
            assert!(!context.app_focused);
            present_agent_notice(
                "session",
                "Agent".into(),
                "Run finished".into(),
                moon_notify::NoticeKind::AgentDone,
                context,
                cx,
            );
        });
        assert!(take_played().is_empty());
        assert_eq!(cx.shown_system_notifications().len(), 1);
    }

    #[gpui::test]
    fn inactive_agent_skips_system_notification_when_disabled(cx: &mut gpui::TestAppContext) {
        install_settings(cx);
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .namespace_mut::<settings::NotificationSettingsContent>()
                        .system_when_inactive = Some(false);
                });
            });
            let context = route_context("session", cx);
            present_agent_notice(
                "session",
                "Agent".into(),
                "Run finished".into(),
                moon_notify::NoticeKind::AgentDone,
                context,
                cx,
            );
            let hub = moon_notify::try_global_hub(cx).expect("hub");
            assert!(hub.read(cx).history().is_empty());
        });
        assert!(cx.shown_system_notifications().is_empty());
    }

    #[gpui::test]
    async fn null_approval_reminder_does_not_fire(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            cx.set_app_identity("com.moon.test", "Moon");
            settings::SettingsStore::update_global(cx, |store, cx| {
                let result = store.set_user_settings(
                    r#"{ "agent_chat": { "approval_reminder_minutes": null } }"#,
                    cx,
                );
                assert!(matches!(
                    result.parse_status,
                    settings::ParseStatus::Success
                ));
            });
            approval_requested(
                agent_spi::SessionHandle("session".into()),
                "Codex".into(),
                "tool".into(),
                cx,
            );
        });
        assert_eq!(cx.shown_system_notifications().len(), 1);
        cx.executor().advance_clock(Duration::from_secs(600));
        cx.executor().run_until_parked();
        assert_eq!(cx.shown_system_notifications().len(), 1);
    }

    #[gpui::test]
    async fn approval_reminder_fires_once_after_configured_minute(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            cx.set_app_identity("com.moon.test", "Moon");
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .namespace_mut::<crate::agent_chat_settings::AgentChatSettingsContent>()
                        .approval_reminder_minutes = Some(1);
                });
            });
            approval_requested(
                agent_spi::SessionHandle("session".into()),
                "Codex".into(),
                "tool".into(),
                cx,
            );
        });
        assert_eq!(cx.shown_system_notifications().len(), 1);
        cx.executor().advance_clock(Duration::from_secs(59));
        cx.executor().run_until_parked();
        assert_eq!(cx.shown_system_notifications().len(), 1);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.executor().run_until_parked();
        assert_eq!(cx.shown_system_notifications().len(), 2);
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.executor().run_until_parked();
        assert_eq!(cx.shown_system_notifications().len(), 2);
    }

    #[gpui::test]
    async fn resolved_approval_does_not_remind(cx: &mut gpui::TestAppContext) {
        install_settings(cx);
        cx.update(|cx| {
            approval_requested(
                agent_spi::SessionHandle("session".into()),
                "Codex".into(),
                "tool".into(),
                cx,
            );
            approval_resolved(
                agent_spi::SessionHandle("session".into()),
                "tool".into(),
                cx,
            );
        });
        cx.executor().advance_clock(Duration::from_secs(600));
        cx.executor().run_until_parked();
        assert_eq!(cx.shown_system_notifications().len(), 1);
    }

    #[test]
    fn legacy_sound_keys_infer_policy_when_sound_block_is_absent() {
        use settings::RootUserSettings as _;
        let disabled = settings::SettingsContent::parse_json_with_comments(
            r#"{ "agent_chat": { "sound_when_done": false, "sound_when_needs_input": false, "sound_on_error": false } }"#,
        )
        .expect("settings");
        assert_eq!(
            audio_policy_from_content(&disabled, false).mode,
            moon_audio::SoundPolicy::Off
        );
        let partial = settings::SettingsContent::parse_json_with_comments(
            r#"{ "agent_chat": { "sound_when_done": true } }"#,
        )
        .expect("settings");
        assert_eq!(
            audio_policy_from_content(&partial, false).mode,
            moon_audio::SoundPolicy::AgentOnly
        );
        let merged = settings::SettingsContent::parse_json_with_comments(
            r#"{ "sound": { "policy": "agent_only", "long_run_seconds": 30 }, "agent_chat": { "sound_when_done": false, "sound_when_needs_input": false, "sound_on_error": false } }"#,
        )
        .expect("settings");
        let inferred = audio_policy_from_content(&merged, false);
        assert_eq!(inferred.mode, moon_audio::SoundPolicy::Off);
        assert_eq!(inferred.long_run_seconds, 30);
        assert_eq!(
            audio_policy_from_content(&merged, true).mode,
            moon_audio::SoundPolicy::AgentOnly
        );
        let explicit_all = settings::SettingsContent::parse_json_with_comments(
            r#"{ "sound": { "policy": "all" }, "agent_chat": { "sound_when_done": false, "sound_when_needs_input": false, "sound_on_error": false } }"#,
        )
        .expect("settings");
        assert_eq!(
            audio_policy_from_content(&explicit_all, true).mode,
            moon_audio::SoundPolicy::All
        );
    }

    #[gpui::test]
    fn legacy_sound_keys_all_false_skip_playback_without_user_policy(
        cx: &mut gpui::TestAppContext,
    ) {
        install_settings(cx);
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                let result = store.set_user_settings(
                    r#"{ "agent_chat": { "sound_when_done": false, "sound_when_needs_input": false, "sound_on_error": false } }"#,
                    cx,
                );
                assert!(matches!(
                    result.parse_status,
                    settings::ParseStatus::Success
                ));
            });
            let context = route_context("session", cx);
            assert!(!context.app_focused);
            present_agent_notice(
                "session",
                "Agent".into(),
                "Run finished".into(),
                moon_notify::NoticeKind::AgentDone,
                context,
                cx,
            );
        });
        assert!(take_played().is_empty());
    }

    #[gpui::test]
    fn sound_policy_all_plays_when_legacy_keys_are_false(cx: &mut gpui::TestAppContext) {
        install_settings(cx);
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                let result = store.set_user_settings(
                    r#"{ "sound": { "policy": "all" }, "agent_chat": { "sound_when_done": false, "sound_when_needs_input": false, "sound_on_error": false } }"#,
                    cx,
                );
                assert!(matches!(
                    result.parse_status,
                    settings::ParseStatus::Success
                ));
            });
        });
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            window.activate_window();
            let mut context = route_context("session", cx);
            assert!(context.app_focused);
            context.run_duration = Some(Duration::from_secs(1));
            present_agent_notice(
                "session",
                "Agent".into(),
                "Run finished".into(),
                moon_notify::NoticeKind::AgentDone,
                context,
                cx,
            );
        });
        assert_eq!(take_played(), vec![Sound::Done]);
    }

    #[gpui::test]
    fn focused_approval_plays_input_only_after_configured_long_run(cx: &mut gpui::TestAppContext) {
        install_settings(cx);
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = crate::session::tests::new_store(directory.path(), cx);
        let (short_id, long_id) = cx.update(|cx| {
            AgentStore::install_as_global_for_test(store.clone(), cx);
            let short = store.update(cx, |store, cx| {
                store.create_session(
                    plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
                    directory.path().to_path_buf(),
                    cx,
                )
            });
            short.update(cx, |session, _| {
                session.set_last_run_started_for_test(Some(std::time::Instant::now()));
            });
            let long = store.update(cx, |store, cx| {
                store.create_session(
                    plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
                    directory.path().to_path_buf(),
                    cx,
                )
            });
            long.update(cx, |session, _| {
                session.set_last_run_started_for_test(Some(
                    std::time::Instant::now()
                        .checked_sub(Duration::from_secs(21))
                        .expect("run start"),
                ));
            });
            (
                short.read(cx).metadata().id.clone(),
                long.read(cx).metadata().id.clone(),
            )
        });
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            window.activate_window();
            assert!(route_context(&short_id, cx).app_focused);
            approval_requested(
                agent_spi::SessionHandle(short_id.into()),
                "Codex".into(),
                "tool-short".into(),
                cx,
            );
            assert!(
                take_played().is_empty(),
                "a focused run under the threshold stays quiet"
            );
            approval_requested(
                agent_spi::SessionHandle(long_id.into()),
                "Codex".into(),
                "tool-long".into(),
                cx,
            );
            assert_eq!(take_played(), vec![Sound::Input]);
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
