use std::sync::Arc;

use auto_update::{AutoUpdateEvent, AutoUpdater, release_notes_url};
use gpui::{
    App, DismissEvent, EventEmitter, FocusHandle, Focusable, TaskExt, Window, actions, prelude::*,
};
use moon_actions::ShowUpdateNotification;
use release_channel::ReleaseChannel;
use semver::Version;
use ui::{AnnouncementToast, ListBulletItem, prelude::*};
use workspace::{
    Workspace,
    notifications::{
        Notification, NotificationId, SuppressEvent, show_app_notification,
        simple_message_notification::MessageNotification,
    },
};

fn working_session_count(cx: &App) -> usize {
    agent_spi::session_directory(cx)
        .map(|directory| directory.read(cx).0.working_session_count(cx))
        .unwrap_or(0)
}

fn restart_message(count: usize) -> Option<SharedString> {
    match count {
        0 => None,
        1 => Some(ui_text::text!(
            "{count} agent session is working and will stop. Restart to install the update?",
            count = count
        )),
        count => Some(ui_text::text!(
            "{count} agent sessions are working and will stop. Restart to install the update?",
            count = count
        )),
    }
}

pub fn restart_to_update(window: &mut Window, cx: &mut App) {
    let count = working_session_count(cx);
    let Some(message) = restart_message(count) else {
        // The count uses the quit guard's `is_working` predicate, so skipping
        // that guard here does not hide a session this dialog would have named.
        // File-save prompts and every other quit guard still run.
        workspace::reload_after_agent_confirmation(cx);
        return;
    };
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        &message,
        None,
        &[
            gpui::PromptButton::new(ui_text::text!("Restart")),
            gpui::PromptButton::cancel(ui_text::text!("Cancel")),
        ],
        cx,
    );
    cx.spawn(async move |cx| {
        if matches!(answer.await, Ok(0)) {
            cx.update(workspace::reload_after_agent_confirmation);
        }
    })
    .detach();
}

actions!(
    auto_update,
    [
        /// Opens the release notes for the current version in a new tab.
        ViewReleaseNotesLocally
    ]
);

pub fn init(cx: &mut App) {
    notify_if_app_was_updated(cx);
    if let Some(updater) = AutoUpdater::get(cx) {
        cx.subscribe(&updater, |_, event: &AutoUpdateEvent, cx| match event {
            AutoUpdateEvent::UpToDate { version } => show_up_to_date_notification(version, cx),
        })
        .detach();
    }
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        workspace.register_action(|workspace, _: &ViewReleaseNotesLocally, window, cx| {
            view_release_notes_locally(workspace, window, cx);
        });

        if matches!(ReleaseChannel::global(cx), ReleaseChannel::Dev) {
            workspace.register_action(|_workspace, _: &ShowUpdateNotification, _window, cx| {
                show_update_notification(cx);
            });
        }
    })
    .detach();
}

fn view_release_notes_locally(
    _workspace: &mut Workspace,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(url) = release_notes_url(cx) {
        cx.open_url(&url);
    }
}

#[derive(Clone)]
struct AnnouncementContent {
    heading: SharedString,
    description: SharedString,
    bullet_items: Vec<SharedString>,
    primary_action_label: SharedString,
    secondary_action_label: SharedString,
    primary_action_url: Option<SharedString>,
    primary_action_callback: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
    secondary_action_url: Option<SharedString>,
    on_dismiss: Option<Arc<dyn Fn(&mut App) + Send + Sync>>,
}

fn announcement_for_version(_version: &Version, _cx: &App) -> Option<AnnouncementContent> {
    None
}

struct AnnouncementToastNotification {
    focus_handle: FocusHandle,
    content: AnnouncementContent,
}

impl AnnouncementToastNotification {
    fn new(content: AnnouncementContent, cx: &mut App) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content,
        }
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        if let Some(on_dismiss) = &self.content.on_dismiss {
            on_dismiss(cx);
        }
    }
}

impl Focusable for AnnouncementToastNotification {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for AnnouncementToastNotification {}
impl EventEmitter<SuppressEvent> for AnnouncementToastNotification {}
impl Notification for AnnouncementToastNotification {}

impl Render for AnnouncementToastNotification {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        AnnouncementToast::new()
            .heading(self.content.heading.clone())
            .description(self.content.description.clone())
            .bullet_items(
                self.content
                    .bullet_items
                    .iter()
                    .map(|item| ListBulletItem::new(item.clone())),
            )
            .primary_action_label(self.content.primary_action_label.clone())
            .secondary_action_label(self.content.secondary_action_label.clone())
            .primary_on_click(cx.listener({
                let url = self.content.primary_action_url.clone();
                let callback = self.content.primary_action_callback.clone();
                move |this, _, window, cx| {
                    if let Some(callback) = &callback {
                        callback(window, cx);
                    }
                    if let Some(url) = &url {
                        cx.open_url(url);
                    }
                    this.dismiss(cx);
                }
            }))
            .secondary_on_click(cx.listener({
                let url = self.content.secondary_action_url.clone();
                move |_, _, _window, cx| {
                    if let Some(url) = &url {
                        cx.open_url(url);
                    }
                }
            }))
            .dismiss_on_click(cx.listener(|this, _, _window, cx| {
                this.dismiss(cx);
            }))
    }
}

struct UpdateNotification;

struct UpToDateNotification;

fn show_up_to_date_notification(version: &Version, cx: &mut App) {
    let mut version = version.clone();
    version.pre = semver::Prerelease::EMPTY;
    version.build = semver::BuildMetadata::EMPTY;
    let app_name = ReleaseChannel::global(cx).display_name();
    let message = ui_text::text!(
        "{app_name} {version} is the latest version.",
        app_name = app_name,
        version = version
    );
    show_app_notification(
        NotificationId::unique::<UpToDateNotification>(),
        cx,
        move |cx| {
            let message = message.clone();
            cx.new(|cx| MessageNotification::new(message, cx).show_suppress_button(false))
        },
    );
}

fn show_update_notification(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    let mut version = updater.read(cx).current_version();
    version.pre = semver::Prerelease::EMPTY;
    version.build = semver::BuildMetadata::EMPTY;
    let app_name = ReleaseChannel::global(cx).display_name();

    if let Some(content) = announcement_for_version(&version, cx) {
        show_app_notification(
            NotificationId::unique::<UpdateNotification>(),
            cx,
            move |cx| cx.new(|cx| AnnouncementToastNotification::new(content.clone(), cx)),
        );
    } else {
        show_app_notification(
            NotificationId::unique::<UpdateNotification>(),
            cx,
            move |cx| {
                let workspace_handle = cx.entity().downgrade();
                let message = ui_text::text!(
                    "Updated to {app_name} {version}",
                    app_name = app_name,
                    version = version
                );
                cx.new(|cx| {
                    MessageNotification::new(message, cx)
                        .primary_message(ui_text::text!("View Release Notes"))
                        .primary_on_click(move |window, cx| {
                            if let Some(workspace) = workspace_handle.upgrade() {
                                workspace.update(cx, |workspace, cx| {
                                    crate::view_release_notes_locally(workspace, window, cx);
                                })
                            }
                            cx.emit(DismissEvent);
                        })
                        .show_suppress_button(false)
                })
            },
        );
    }
}

/// Shows a notification across all workspaces if an update was previously automatically installed
/// and this notification had not yet been shown.
pub fn notify_if_app_was_updated(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    let should_show_notification = updater.read(cx).should_show_update_notification(cx);

    cx.spawn(async move |cx| {
        let should_show_notification = should_show_notification.await?;

        if should_show_notification {
            cx.update(|cx| {
                show_update_notification(cx);
                updater.update(cx, |updater, cx| {
                    updater
                        .set_should_show_update_notification(false, cx)
                        .detach_and_log_err(cx);
                });
            });
        }
        anyhow::Ok(())
    })
    .detach();
}

#[cfg(test)]
mod restart_tests {
    use super::*;

    #[test]
    fn restart_message_mentions_stopped_sessions() {
        assert_eq!(restart_message(0), None);
        assert_eq!(
            restart_message(1).as_deref(),
            Some("1 agent session is working and will stop. Restart to install the update?")
        );
        assert_eq!(
            restart_message(2).as_deref(),
            Some("2 agent sessions are working and will stop. Restart to install the update?")
        );
    }

    fn init_restart_test(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    fn install_working_sessions(count: usize, cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let registry = moon_kernel::init(cx);
            let plugin_id = moon_kernel::PluginId::new_static("test.auto_update.sessions");
            registry
                .register(moon_kernel::LegacyInitPlugin::new(
                    moon_kernel::PluginManifest::new(plugin_id.clone(), "Sessions".into())
                        .provides_foreground(&agent_spi::AGENT_SESSION_DIRECTORY),
                    move |plugin_context, cx| {
                        let fake =
                            agent_spi::FakeSessionDirectory::with_working_sessions(count);
                        let directory = cx.new(|_| agent_spi::SessionDirectory(fake));
                        plugin_context
                            .provide_foreground(&agent_spi::AGENT_SESSION_DIRECTORY, directory)?;
                        Ok(())
                    },
                ))
                .expect("register session directory");
            registry
                .activate_plugin(&plugin_id, cx)
                .expect("activate session directory");
        });
    }

    async fn open_update_window(
        working_sessions: usize,
        cx: &mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<workspace::MultiWorkspace>,
        &mut gpui::VisualTestContext,
    ) {
        init_restart_test(cx);
        install_working_sessions(working_sessions, cx);
        let fs = fs::FakeFs::new(cx.executor());
        let project = project::Project::test(fs, [], cx).await;
        cx.add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx))
    }

    #[gpui::test]
    async fn zero_working_sessions_reload_without_the_agent_guard(cx: &mut gpui::TestAppContext) {
        let (_workspace, cx) = open_update_window(0, cx).await;
        let _agent_guard = cx.update(|_window, cx| {
            workspace::register_agent_quit_guard(cx, |_| {
                Some("An agent is still working.".to_string())
            })
        });
        let mut restart = cx.expect_restart();
        cx.update(|window, cx| restart_to_update(window, cx));
        cx.run_until_parked();
        assert!(
            !cx.has_pending_prompt(),
            "zero sessions must not ask, pending {:?}",
            cx.pending_prompt()
        );
        assert!(
            matches!(restart.try_recv(), Ok(Some(_))),
            "reload did not run"
        );
    }

    #[gpui::test]
    async fn working_sessions_restart_once_and_keep_other_guards(cx: &mut gpui::TestAppContext) {
        let (_workspace, cx) = open_update_window(2, cx).await;
        let _agent_guard = cx.update(|_window, cx| {
            workspace::register_agent_quit_guard(cx, |_| {
                Some("An agent is still working.".to_string())
            })
        });
        let _other_guard = cx.update(|_window, cx| {
            workspace::register_quit_guard(cx, |_| Some("Build running".to_string()))
        });
        let mut restart = cx.expect_restart();
        cx.update(|window, cx| restart_to_update(window, cx));
        assert_eq!(
            cx.pending_prompt().map(|(message, _)| message),
            Some(
                "2 agent sessions are working and will stop. Restart to install the update?"
                    .to_string()
            )
        );
        cx.simulate_prompt_answer("Restart");
        cx.run_until_parked();
        assert_eq!(
            cx.pending_prompt().map(|(message, _)| message),
            Some("Build running".to_string()),
            "the agent guard must not ask again"
        );
        cx.simulate_prompt_answer("Close Moon");
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt(), "no third prompt");
        assert!(
            matches!(restart.try_recv(), Ok(Some(_))),
            "reload did not run"
        );
    }

    #[gpui::test]
    async fn working_sessions_cancel_does_not_reload(cx: &mut gpui::TestAppContext) {
        let (_workspace, cx) = open_update_window(1, cx).await;
        let _agent_guard = cx.update(|_window, cx| {
            workspace::register_agent_quit_guard(cx, |_| {
                Some("An agent is still working.".to_string())
            })
        });
        let mut restart = cx.expect_restart();
        cx.update(|window, cx| restart_to_update(window, cx));
        assert_eq!(
            cx.pending_prompt().map(|(message, _)| message),
            Some(
                "1 agent session is working and will stop. Restart to install the update?"
                    .to_string()
            )
        );
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(
            !cx.has_pending_prompt(),
            "cancel must not fall through to the quit guard, pending {:?}",
            cx.pending_prompt()
        );
        assert!(
            matches!(restart.try_recv(), Ok(None)),
            "cancel must not reload"
        );
    }
}
