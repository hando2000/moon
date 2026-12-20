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
            // AgentError card: the error sound is for when Moon is not focused; a focused
            // person already sees the error card and toast, however long the run was.
            let long_run = base != Sound::Error
                && context
                    .run_duration
                    .is_some_and(|duration| duration > threshold);
            if !context.app_focused || long_run {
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

fn provider_source(kind: &agent_spi::AgentProfileId, cx: &App) -> moon_notify::NoticeSource {
    moon_notify::NoticeSource::Provider {
        id: kind.as_str().to_owned().into(),
        display: agent_spi::agent_registry(cx).display_name(kind),
        icon: crate::orbit::provider_logo(kind, cx),
    }
}

/// The provider a session's toasts are badged with: its real logo, never Moon's mark.
fn provider_source_for_session(
    session_id: &str,
    provider_name: Option<&str>,
    cx: &App,
) -> moon_notify::NoticeSource {
    let session_kind = AgentStore::try_global(cx).and_then(|store| {
        store
            .read(cx)
            .sessions_metadata()
            .find(|metadata| metadata.id == session_id)
            .map(|metadata| metadata.kind.clone())
    });
    let kind = session_kind.or_else(|| {
        let provider_name = provider_name?;
        agent_spi::agent_registry(cx)
            .descriptors()
            .into_iter()
            .find(|descriptor| descriptor.display_name.as_ref() == provider_name)
            .map(|descriptor| descriptor.id)
    });
    match kind {
        Some(kind) => provider_source(&kind, cx),
        None => {
            let display: SharedString = match provider_name {
                Some(provider_name) => provider_name.to_owned().into(),
                None => ui_text::text!("Agent"),
            };
            moon_notify::NoticeSource::Provider {
                id: display.clone(),
                display,
                icon: ui::IconName::AgentBot,
            }
        }
    }
}

fn source_display(source: &moon_notify::NoticeSource) -> SharedString {
    match source {
        moon_notify::NoticeSource::Provider { display, .. } => display.clone(),
        _ => ui_text::text!("Agent"),
    }
}

/// Pending agent changes of one session, as the "agent done" toast states them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ChangeSummary {
    files: usize,
    additions: u32,
    deletions: u32,
}

fn pending_change_summary(session_id: &str, cx: &App) -> Option<ChangeSummary> {
    let tracker = agent_changes::agent_changes(cx)?;
    let mut paths = std::collections::HashSet::new();
    let mut summary = ChangeSummary {
        files: 0,
        additions: 0,
        deletions: 0,
    };
    for hunk in tracker
        .read(cx)
        .hunks(agent_changes::HunkFilter::PendingOnly, cx)
    {
        if hunk.session.session_id.as_ref() != session_id
            || !matches!(hunk.status, agent_changes::HunkStatus::Pending)
        {
            continue;
        }
        summary.additions = summary.additions.saturating_add(hunk.additions);
        summary.deletions = summary.deletions.saturating_add(hunk.deletions);
        paths.insert(hunk.path);
    }
    summary.files = paths.len();
    (summary.files > 0).then_some(summary)
}

fn kept_changes_sentence(files: usize) -> SharedString {
    if files == 1 {
        ui_text::text!("Your 1 unreviewed file is kept.")
    } else {
        ui_text::text!("Your {count} unreviewed files are kept.", count = files)
    }
}

/// Title and sub line of an agent toast (Toast card and `copy.csv` `toast.agent.*`): literal,
/// naming the provider, with the session title when there is nothing more specific to say.
fn agent_toast_copy(
    kind: moon_notify::NoticeKind,
    provider_name: &str,
    session_title: &str,
    changes: Option<ChangeSummary>,
) -> (SharedString, SharedString) {
    match kind {
        moon_notify::NoticeKind::AgentDone => {
            let title = ui_text::text!("{provider} finished.", provider = provider_name);
            let body = match changes {
                Some(changes) if changes.files == 1 => ui_text::text!(
                    "1 file changed, +{additions} −{deletions} · Review",
                    additions = changes.additions,
                    deletions = changes.deletions
                ),
                Some(changes) => ui_text::text!(
                    "{files} files changed, +{additions} −{deletions} · Review",
                    files = changes.files,
                    additions = changes.additions,
                    deletions = changes.deletions
                ),
                None => session_title.to_owned().into(),
            };
            (title, body)
        }
        moon_notify::NoticeKind::AgentError => {
            let title = ui_text::text!("{provider} stopped unexpectedly", provider = provider_name);
            let body = match changes {
                Some(changes) => format!(
                    "{session_title} · {}",
                    kept_changes_sentence(changes.files)
                )
                .into(),
                None => session_title.to_owned().into(),
            };
            (title, body)
        }
        _ => (
            ui_text::text!("{provider} needs your input", provider = provider_name),
            session_title.to_owned().into(),
        ),
    }
}

/// "Needs you" toasts fill only the allowing action; every other one ("Deny") is a ghost.
fn apply_needs_you_action_styles(notice: &mut moon_notify::Notice) {
    for action in notice.actions.iter_mut() {
        if action.style != moon_notify::NoticeActionStyle::PrimaryHuman {
            action.style = moon_notify::NoticeActionStyle::Ghost;
        }
    }
}

fn approval_notice(
    key: &str,
    provider_name: &str,
    source: moon_notify::NoticeSource,
) -> moon_notify::Notice {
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
        source,
        kind: moon_notify::NoticeKind::AgentNeedsYou,
        title: ui_text::text!("{provider} needs your call", provider = provider_name),
        body: Some(ui_text::text!("Waiting for permission")),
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
    let Some(agent_spi::SessionTarget::ToolRow {
        session,
        tool_use_id,
    }) = approval_target(key)
    else {
        return;
    };
    let session_id = session.0;
    let source = provider_source_for_session(&session_id, Some(provider_name), cx);
    let mut notice = approval_notice(key, provider_name, source);
    crate::session::approval::decorate(&mut notice, &session_id, &tool_use_id, cx);
    apply_needs_you_action_styles(&mut notice);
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
            body: ui_text::text!("Waiting for permission"),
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
        source: provider_source_for_session(id, None, cx),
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
        let (id, kind) = match event {
            StoreEvent::SessionFinished { id, errored: false } => {
                (id.clone(), moon_notify::NoticeKind::AgentDone)
            }
            StoreEvent::SessionFinished { id, errored: true } => {
                (id.clone(), moon_notify::NoticeKind::AgentError)
            }
            StoreEvent::SessionNeedsInput { id } => {
                (id.clone(), moon_notify::NoticeKind::AgentNeedsYou)
            }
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
        let provider_name = source_display(&provider_source(&metadata.kind, cx));
        let (title, body) = agent_toast_copy(
            kind,
            &provider_name,
            &crate::session::display_title(&metadata.title),
            pending_change_summary(&id, cx),
        );
        present_agent_notice(&id, title, body, kind, context, cx);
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
        assert_eq!(notifications[0].title.as_ref(), "Codex needs your call");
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
        let notice = approval_notice(
            "moon-approval:[\"session\",\"tool\"]",
            "Codex",
            moon_notify::NoticeSource::Provider {
                id: "codex".into(),
                display: "Codex".into(),
                icon: ui::IconName::AgentCodex,
            },
        );
        assert_eq!(notice.title.as_ref(), "Codex needs your call");
        assert!(notice.actions.is_empty());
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

    fn codex_source() -> moon_notify::NoticeSource {
        moon_notify::NoticeSource::Provider {
            id: "codex".into(),
            display: "Codex".into(),
            icon: ui::IconName::AgentCodex,
        }
    }

    #[test]
    fn agent_toast_copy_is_literal_and_names_the_provider() {
        use moon_notify::NoticeKind;

        assert_eq!(
            agent_toast_copy(
                NoticeKind::AgentDone,
                "Claude",
                "Fix the parser",
                Some(ChangeSummary {
                    files: 3,
                    additions: 48,
                    deletions: 12,
                }),
            ),
            (
                "Claude finished.".into(),
                "3 files changed, +48 −12 · Review".into()
            )
        );
        assert_eq!(
            agent_toast_copy(
                NoticeKind::AgentDone,
                "Claude",
                "Fix the parser",
                Some(ChangeSummary {
                    files: 1,
                    additions: 2,
                    deletions: 0,
                }),
            )
            .1
            .as_ref(),
            "1 file changed, +2 −0 · Review"
        );
        assert_eq!(
            agent_toast_copy(NoticeKind::AgentDone, "Claude", "Fix the parser", None),
            ("Claude finished.".into(), "Fix the parser".into())
        );
        assert_eq!(
            agent_toast_copy(
                NoticeKind::AgentError,
                "OpenCode",
                "Fix the parser",
                Some(ChangeSummary {
                    files: 2,
                    additions: 9,
                    deletions: 4,
                }),
            ),
            (
                "OpenCode stopped unexpectedly".into(),
                "Fix the parser · Your 2 unreviewed files are kept.".into()
            )
        );
        assert_eq!(
            agent_toast_copy(NoticeKind::AgentError, "OpenCode", "Fix the parser", None),
            (
                "OpenCode stopped unexpectedly".into(),
                "Fix the parser".into()
            )
        );
        assert_eq!(
            agent_toast_copy(NoticeKind::AgentNeedsYou, "Codex", "Fix the parser", None),
            ("Codex needs your input".into(), "Fix the parser".into())
        );
        assert_eq!(
            kept_changes_sentence(1).as_ref(),
            "Your 1 unreviewed file is kept."
        );
    }

    #[test]
    fn needs_you_toast_allows_in_human_style_denies_as_ghost_and_never_times_out() {
        use moon_notify::{ChannelRouter as _, NoticeActionStyle};

        let mut notice = approval_notice(
            "moon-approval:[\"session\",\"tool\"]",
            "Codex",
            codex_source(),
        );
        for (label, style) in [
            ("Allow", NoticeActionStyle::PrimaryHuman),
            ("Deny", NoticeActionStyle::Secondary),
        ] {
            notice.actions.push(moon_notify::NoticeAction {
                label: label.into(),
                action: Box::new(menu::Cancel),
                style,
                keybinding_context: None,
            });
        }
        apply_needs_you_action_styles(&mut notice);
        assert_eq!(
            notice
                .actions
                .iter()
                .map(|action| (action.label.as_ref(), action.style))
                .collect::<Vec<_>>(),
            [
                ("Allow", NoticeActionStyle::PrimaryHuman),
                ("Deny", NoticeActionStyle::Ghost)
            ]
        );

        let hidden_session = moon_notify::RouteContext::default();
        let route = moon_notify::DefaultChannelRouter.route(&notice, &hidden_session);
        assert_eq!(route.channels.as_slice(), [moon_notify::Channel::Toast]);
        assert_eq!(route.auto_dismiss, None);

        let done = moon_notify::Notice {
            kind: moon_notify::NoticeKind::AgentDone,
            actions: Default::default(),
            ..approval_notice(
                "moon-approval:[\"session\",\"tool\"]",
                "Codex",
                codex_source(),
            )
        };
        assert_eq!(
            moon_notify::DefaultChannelRouter
                .route(&done, &hidden_session)
                .auto_dismiss,
            Some(Duration::from_secs(5))
        );
        let error = moon_notify::Notice {
            kind: moon_notify::NoticeKind::AgentError,
            ..done
        };
        assert_eq!(
            moon_notify::DefaultChannelRouter
                .route(&error, &hidden_session)
                .auto_dismiss,
            None
        );
    }

    #[gpui::test]
    fn error_sound_plays_only_when_moon_is_not_focused(cx: &mut gpui::TestAppContext) {
        install_settings(cx);
        cx.update(|cx| {
            let long_run = Some(Duration::from_secs(600));
            let focused = moon_notify::RouteContext {
                app_focused: true,
                run_duration: long_run,
                ..moon_notify::RouteContext::default()
            };
            let unfocused = moon_notify::RouteContext {
                app_focused: false,
                run_duration: None,
                ..moon_notify::RouteContext::default()
            };
            assert_eq!(
                audible(moon_notify::NoticeKind::AgentError, &focused, cx),
                None
            );
            assert_eq!(
                audible(moon_notify::NoticeKind::AgentError, &unfocused, cx),
                Some(Sound::Error)
            );
            assert_eq!(
                audible(moon_notify::NoticeKind::AgentDone, &focused, cx),
                Some(Sound::Done)
            );
        });
    }

    #[gpui::test]
    fn agent_notices_carry_the_real_provider_logo(cx: &mut gpui::TestAppContext) {
        install_settings(cx);
        cx.update(|cx| {
            crate::init_test_agents(cx);
            let registry = agent_spi::agent_registry(cx);
            let descriptors = registry.descriptors();
            assert!(descriptors.len() >= 4);
            for descriptor in descriptors {
                match provider_source(&descriptor.id, cx) {
                    moon_notify::NoticeSource::Provider { id, display, icon } => {
                        assert_eq!(id.as_ref(), descriptor.id.as_str());
                        assert_eq!(display, descriptor.display_name);
                        assert_eq!(icon, descriptor.logo_mono);
                    }
                    other => panic!("expected a provider source, got {other:?}"),
                }
            }

            let codex = registry
                .get(&plugin_agent_codex::CODEX_PROFILE_ID)
                .expect("codex descriptor");
            match provider_source_for_session("unknown session", Some(&codex.display_name), cx) {
                moon_notify::NoticeSource::Provider { icon, .. } => {
                    assert_eq!(icon, codex.logo_mono)
                }
                other => panic!("expected a provider source, got {other:?}"),
            }
            match provider_source_for_session("unknown session", Some("Mystery"), cx) {
                moon_notify::NoticeSource::Provider { display, icon, .. } => {
                    assert_eq!(display.as_ref(), "Mystery");
                    assert_eq!(icon, ui::IconName::AgentBot);
                }
                other => panic!("expected a provider source, got {other:?}"),
            }

            present_agent_notice(
                "session",
                "Agent finished.".into(),
                "Fix the parser".into(),
                moon_notify::NoticeKind::AgentDone,
                moon_notify::RouteContext::default(),
                cx,
            );
            let hub = moon_notify::try_global_hub(cx).expect("hub");
            let visible = hub.read(cx).visible_notices();
            assert_eq!(visible.len(), 1);
            assert!(matches!(
                visible[0].notice.source,
                moon_notify::NoticeSource::Provider { .. }
            ));
        });
    }
}
