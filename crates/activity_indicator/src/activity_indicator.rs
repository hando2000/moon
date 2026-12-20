use agent_spi::{SessionHandle, SessionPhase};
use auto_update::DismissMessage;
use editor::Editor;
use extension_host::{ExtensionOperation, ExtensionStore};
use futures::StreamExt;
use gpui::{
    App, Context, Entity, EventEmitter, InteractiveElement as _, ParentElement as _, Render,
    SharedString, Styled, Task, Window, actions,
};
use language::{
    BinaryStatus, LanguageServerId, LanguageServerName, LanguageServerStatusUpdate, ServerHealth,
};
use lsp::LanguageServerSelector;
use project::{
    LanguageServerProgress, LspStoreEvent, ProgressToken, Project, ProjectEnvironmentEvent,
    git_store::{GitStoreEvent, Repository},
};
use project_debugger::ProjectDebuggerExt as _;
use smallvec::SmallVec;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fmt::Write,
    sync::Arc,
    time::{Duration, Instant},
};
use ui::{ButtonLike, ContextMenu, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::truncate_and_trailoff;
use workspace::{
    StatusItemView, Workspace,
    item::ItemHandle,
    status_bar::{self, StatusProgress},
};

const GIT_OPERATION_DELAY: Duration = Duration::from_millis(0);
pub const DEFERRED_SCAN_MESSAGE_TIMEOUT: Duration = Duration::from_secs(10);

actions!(
    activity_indicator,
    [
        /// Displays error messages from language servers in the status bar.
        ShowErrorMessage
    ]
);

pub enum Event {
    ShowStatus {
        server_name: LanguageServerName,
        status: SharedString,
    },
}

pub struct ActivityIndicator {
    statuses: Vec<ServerStatus>,
    project: Entity<Project>,
    context_menu_handle: PopoverMenuHandle<ContextMenu>,
    fs_jobs: Vec<fs::JobInfo>,
    deferred_scan_message: DeferredScanMessage,
}

#[derive(Default)]
enum DeferredScanMessage {
    #[default]
    Undetected,
    Pending,
    Shown {
        _dismiss_timer: Task<()>,
    },
    Dismissed,
}

#[derive(Debug)]
struct ServerStatus {
    name: LanguageServerName,
    status: LanguageServerStatusUpdate,
}

struct PendingWork<'a> {
    language_server_id: LanguageServerId,
    progress_token: &'a ProgressToken,
    progress: &'a LanguageServerProgress,
}

enum ActivityIcon {
    /// Wait state painted with [`ui::PhaseLoader`] through [`Button::loading`].
    Phase,
    Icon(IconName),
}

struct Content {
    icon: ActivityIcon,
    message: String,
    /// Language servers that stopped, drawn as "⊗ rust-analyzer crashed · Restart".
    failed_servers: Option<SharedString>,
    on_click:
        Option<Arc<dyn Fn(&mut ActivityIndicator, &mut Window, &mut Context<ActivityIndicator>)>>,
    tooltip_message: Option<String>,
}

impl ActivityIndicator {
    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<ActivityIndicator> {
        let project = workspace.project().clone();
        let this = cx.new(|cx| {
            let fs = project.read(cx).fs().clone();
            let mut job_events = fs.subscribe_to_jobs();
            cx.spawn(async move |this, cx| {
                while let Some(job_event) = job_events.next().await {
                    this.update(cx, |this: &mut ActivityIndicator, cx| {
                        match job_event {
                            fs::JobEvent::Started { info } => {
                                this.fs_jobs.retain(|j| j.id != info.id);
                                this.fs_jobs.push(info);
                            }
                            fs::JobEvent::Completed { id } => {
                                this.fs_jobs.retain(|j| j.id != id);
                            }
                        }
                        cx.notify();
                    })?;
                }
                anyhow::Ok(())
            })
            .detach();

            cx.subscribe(
                &project.read(cx).lsp_store(),
                |activity_indicator, _, event, cx| {
                    if let LspStoreEvent::LanguageServerUpdate { name, message, .. } = event {
                        if let proto::update_language_server::Variant::StatusUpdate(status_update) =
                            message
                        {
                            let Some(name) = name.clone() else {
                                return;
                            };
                            let status = match &status_update.status {
                                Some(proto::status_update::Status::Binary(binary_status)) => {
                                    if let Some(binary_status) =
                                        proto::ServerBinaryStatus::try_from(*binary_status).ok()
                                    {
                                        let binary_status = match binary_status {
                                            proto::ServerBinaryStatus::None => BinaryStatus::None,
                                            proto::ServerBinaryStatus::CheckingForUpdate => {
                                                BinaryStatus::CheckingForUpdate
                                            }
                                            proto::ServerBinaryStatus::Downloading => {
                                                BinaryStatus::Downloading
                                            }
                                            proto::ServerBinaryStatus::Starting => {
                                                BinaryStatus::Starting
                                            }
                                            proto::ServerBinaryStatus::Stopping => {
                                                BinaryStatus::Stopping
                                            }
                                            proto::ServerBinaryStatus::Stopped => {
                                                BinaryStatus::Stopped
                                            }
                                            proto::ServerBinaryStatus::Failed => {
                                                let Some(error) = status_update.message.clone()
                                                else {
                                                    return;
                                                };
                                                BinaryStatus::Failed { error }
                                            }
                                        };
                                        LanguageServerStatusUpdate::Binary(binary_status)
                                    } else {
                                        return;
                                    }
                                }
                                Some(proto::status_update::Status::Health(health_status)) => {
                                    if let Some(health) =
                                        proto::ServerHealth::try_from(*health_status).ok()
                                    {
                                        let health = match health {
                                            proto::ServerHealth::Ok => ServerHealth::Ok,
                                            proto::ServerHealth::Warning => ServerHealth::Warning,
                                            proto::ServerHealth::Error => ServerHealth::Error,
                                        };
                                        LanguageServerStatusUpdate::Health(
                                            health,
                                            status_update.message.clone().map(SharedString::from),
                                        )
                                    } else {
                                        return;
                                    }
                                }
                                None => return,
                            };

                            activity_indicator.statuses.retain(|s| s.name != name);
                            activity_indicator
                                .statuses
                                .push(ServerStatus { name, status });
                        }
                        cx.notify()
                    }
                },
            )
            .detach();

            cx.subscribe(
                &project.read(cx).environment().clone(),
                |_, _, event, cx| match event {
                    ProjectEnvironmentEvent::ErrorsUpdated => cx.notify(),
                },
            )
            .detach();

            cx.subscribe(
                &project.read(cx).git_store().clone(),
                |_, _, event: &GitStoreEvent, cx| {
                    if let project::git_store::GitStoreEvent::JobsUpdated = event {
                        cx.notify()
                    }
                },
            )
            .detach();

            cx.subscribe(
                &project,
                |this, _, event: &project::Event, cx| match event {
                    project::Event::WorktreeAdded(_)
                    | project::Event::WorktreeRemoved(_)
                    | project::Event::WorktreeUpdatedEntries(..) => {
                        this.update_deferred_scan_status(cx);
                    }
                    _ => {}
                },
            )
            .detach();

            let mut this = Self {
                statuses: Vec::new(),
                project: project.clone(),
                context_menu_handle: PopoverMenuHandle::default(),
                fs_jobs: Vec::new(),
                deferred_scan_message: DeferredScanMessage::default(),
            };
            this.update_deferred_scan_status(cx);
            this
        });

        cx.subscribe_in(&this, window, move |_, _, event, window, cx| match event {
            Event::ShowStatus {
                server_name,
                status,
            } => {
                let create_buffer =
                    project.update(cx, |project, cx| project.create_buffer(None, false, cx));
                let status = status.clone();
                let server_name = server_name.clone();
                cx.spawn_in(window, async move |workspace, cx| {
                    let buffer = create_buffer.await?;
                    buffer.update(cx, |buffer, cx| {
                        buffer.edit(
                            [(
                                0..0,
                                ui_text::text!(
                                    "Language server {server_name}:\n\n{status}",
                                    server_name = server_name,
                                    status = status
                                ),
                            )],
                            None,
                            cx,
                        );
                        buffer.set_capability(language::Capability::ReadOnly, cx);
                    });
                    workspace.update_in(cx, |workspace, window, cx| {
                        workspace.add_item_to_active_pane(
                            Box::new(cx.new(|cx| {
                                let mut editor = Editor::for_buffer(buffer, None, window, cx);
                                editor.set_read_only(true);
                                editor
                            })),
                            None,
                            true,
                            window,
                            cx,
                        );
                    })?;

                    anyhow::Ok(())
                })
                .detach();
            }
        })
        .detach();
        this
    }

    fn show_error_message(&mut self, _: &ShowErrorMessage, _: &mut Window, cx: &mut Context<Self>) {
        let mut status_message_shown = false;
        self.statuses.retain(|status| match &status.status {
            LanguageServerStatusUpdate::Binary(BinaryStatus::Failed { error })
                if !status_message_shown =>
            {
                cx.emit(Event::ShowStatus {
                    server_name: status.name.clone(),
                    status: SharedString::from(error),
                });
                status_message_shown = true;
                false
            }
            LanguageServerStatusUpdate::Health(
                ServerHealth::Error | ServerHealth::Warning,
                status_string,
            ) if !status_message_shown => match status_string {
                Some(error) => {
                    cx.emit(Event::ShowStatus {
                        server_name: status.name.clone(),
                        status: error.clone(),
                    });
                    status_message_shown = true;
                    false
                }
                None => false,
            },
            _ => true,
        });
    }

    fn dismiss_message(&mut self, _: &DismissMessage, _: &mut Window, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| {
            if project.last_formatting_failure(cx).is_some() {
                project.reset_last_formatting_failure(cx);
                true
            } else {
                false
            }
        });
    }

    fn pending_language_server_work<'a>(
        &self,
        cx: &'a App,
    ) -> impl Iterator<Item = PendingWork<'a>> {
        self.project
            .read(cx)
            .language_server_statuses(cx)
            .rev()
            .flat_map(|(server_id, status)| {
                let mut pending_work = status
                    .pending_work
                    .iter()
                    .map(|(progress_token, progress)| PendingWork {
                        language_server_id: server_id,
                        progress_token,
                        progress,
                    })
                    .collect::<SmallVec<[_; 4]>>();
                pending_work.sort_by_key(|work| Reverse(work.progress.last_update_at));
                pending_work
            })
    }

    fn restart_failed_servers(&mut self, servers: &[LanguageServerName], cx: &mut Context<Self>) {
        self.statuses
            .retain(|status| !servers.contains(&status.name));
        self.project.update(cx, |project, cx| {
            let buffers = project.buffer_store().read(cx).buffers().collect();
            let selectors = servers
                .iter()
                .cloned()
                .map(LanguageServerSelector::Name)
                .collect();
            project.restart_language_servers_for_buffers(buffers, selectors, true, cx);
        });
        cx.notify();
    }

    fn pending_environment_error<'a>(&'a self, cx: &'a App) -> Option<&'a String> {
        self.project.read(cx).peek_environment_error(cx)
    }

    fn update_deferred_scan_status(&mut self, cx: &mut Context<Self>) {
        let has_deferred_scan_dirs = self.project.read(cx).visible_worktrees(cx).any(|worktree| {
            let worktree = worktree.read(cx);
            worktree.deferred_scan_dir_count() > 0
                && worktree.as_local().is_none_or(|local_worktree| {
                    local_worktree.settings().file_scan_depth.is_some()
                })
        });
        match &self.deferred_scan_message {
            DeferredScanMessage::Undetected if has_deferred_scan_dirs => {
                self.deferred_scan_message = DeferredScanMessage::Pending;
                cx.notify();
            }
            DeferredScanMessage::Pending | DeferredScanMessage::Shown { .. }
                if !has_deferred_scan_dirs =>
            {
                self.deferred_scan_message = DeferredScanMessage::Undetected;
                cx.notify();
            }
            DeferredScanMessage::Dismissed if !has_deferred_scan_dirs => {
                self.deferred_scan_message = DeferredScanMessage::Undetected;
            }
            _ => {}
        }
    }

    #[cfg(feature = "test-support")]
    pub fn message_to_render(&mut self, cx: &mut Context<Self>) -> Option<String> {
        self.content_to_render(cx).map(|content| content.message)
    }

    fn content_to_render(&mut self, cx: &mut Context<Self>) -> Option<Content> {
        if let Some(content) = self.primary_content(cx) {
            return Some(content);
        }
        self.deferred_scan_content(cx)
    }

    fn primary_content(&mut self, cx: &mut Context<Self>) -> Option<Content> {
        // Show if any direnv calls failed
        if let Some(message) = self.pending_environment_error(cx) {
            return Some(Content {
                failed_servers: None,
                icon: ActivityIcon::Icon(IconName::Warning),
                message: message.clone(),
                on_click: Some(Arc::new(move |this, window, cx| {
                    this.project.update(cx, |project, cx| {
                        project.pop_environment_error(cx);
                    });
                    window.dispatch_action(Box::new(workspace::OpenLog), cx);
                })),
                tooltip_message: None,
            });
        }
        // Show any language server has pending activity.
        {
            let mut pending_work = self.pending_language_server_work(cx);
            if let Some(PendingWork {
                progress_token,
                progress,
                ..
            }) = pending_work.next()
            {
                let mut message = progress.title.clone().unwrap_or(progress_token.to_string());

                if let Some(percentage) = progress.percentage {
                    write!(&mut message, " ({}%)", percentage).unwrap();
                }

                if let Some(progress_message) = progress.message.as_ref() {
                    message.push_str(": ");
                    message.push_str(progress_message);
                }

                let additional_work_count = pending_work.count();
                if additional_work_count > 0 {
                    message = ui_text::text!(
                        "{message} + {count} more",
                        message = message,
                        count = additional_work_count
                    )
                    .to_string();
                }

                return Some(Content {
                    failed_servers: None,
                    icon: ActivityIcon::Phase,
                    message,
                    on_click: None,
                    tooltip_message: None,
                });
            }
        }

        if let Some(dap_store) = self.project.read(cx).dap_store()
            && let Some(session) = dap_store
                .read(cx)
                .sessions()
                .find(|session| !session.read(cx).is_started())
        {
            return Some(Content {
                failed_servers: None,
                icon: ActivityIcon::Phase,
                message: ui_text::text!("Debug: {adapter}", adapter = session.read(cx).adapter())
                    .to_string(),
                tooltip_message: session.read(cx).label().map(|label| label.to_string()),
                on_click: None,
            });
        }

        let current_job = self
            .project
            .read(cx)
            .active_repository(cx)
            .map(|r| r.read(cx))
            .and_then(Repository::current_job);
        // Show any long-running git command
        if let Some(job_info) = current_job
            && Instant::now() - job_info.start >= GIT_OPERATION_DELAY
        {
            return Some(Content {
                failed_servers: None,
                icon: ActivityIcon::Phase,
                message: job_info.message.into(),
                on_click: None,
                tooltip_message: None,
            });
        }

        // Show any long-running fs command
        for fs_job in &self.fs_jobs {
            if Instant::now().duration_since(fs_job.start) >= GIT_OPERATION_DELAY {
                return Some(Content {
                    failed_servers: None,
                    icon: ActivityIcon::Phase,
                    message: fs_job.message.clone().into(),
                    on_click: None,
                    tooltip_message: None,
                });
            }
        }

        // Show any language server installation info.
        let mut downloading = SmallVec::<[_; 3]>::new();
        let mut checking_for_update = SmallVec::<[_; 3]>::new();
        let mut failed = SmallVec::<[_; 3]>::new();
        let mut health_messages = SmallVec::<[_; 3]>::new();
        let mut servers_to_clear_statuses = HashSet::<LanguageServerName>::default();
        for status in &self.statuses {
            match &status.status {
                LanguageServerStatusUpdate::Binary(
                    BinaryStatus::Starting | BinaryStatus::Stopping,
                ) => {}
                LanguageServerStatusUpdate::Binary(BinaryStatus::Stopped) => {
                    servers_to_clear_statuses.insert(status.name.clone());
                }
                LanguageServerStatusUpdate::Binary(BinaryStatus::CheckingForUpdate) => {
                    checking_for_update.push(status.name.clone());
                }
                LanguageServerStatusUpdate::Binary(BinaryStatus::Downloading) => {
                    downloading.push(status.name.clone());
                }
                LanguageServerStatusUpdate::Binary(BinaryStatus::Failed { .. }) => {
                    failed.push(status.name.clone());
                }
                LanguageServerStatusUpdate::Binary(BinaryStatus::None) => {}
                LanguageServerStatusUpdate::Health(health, server_status) => match server_status {
                    Some(server_status) => {
                        health_messages.push((status.name.clone(), *health, server_status.clone()));
                    }
                    None => {
                        servers_to_clear_statuses.insert(status.name.clone());
                    }
                },
            }
        }
        self.statuses
            .retain(|status| !servers_to_clear_statuses.contains(&status.name));

        health_messages.sort_by_key(|(_, health, _)| match health {
            ServerHealth::Error => 2,
            ServerHealth::Warning => 1,
            ServerHealth::Ok => 0,
        });

        if !downloading.is_empty() {
            return Some(Content {
                failed_servers: None,
                icon: ActivityIcon::Icon(IconName::Download),
                message: ui_text::text!(
                    "Downloading {servers}...",
                    servers = downloading.iter().map(|name| name.as_ref()).fold(
                        String::new(),
                        |mut acc, s| {
                            if !acc.is_empty() {
                                acc.push_str(", ");
                            }
                            acc.push_str(s);
                            acc
                        }
                    )
                )
                .to_string(),
                on_click: Some(Arc::new(move |this, window, cx| {
                    this.statuses
                        .retain(|status| !downloading.contains(&status.name));
                    this.dismiss_message(&DismissMessage, window, cx)
                })),
                tooltip_message: None,
            });
        }

        if !checking_for_update.is_empty() {
            return Some(Content {
                failed_servers: None,
                icon: ActivityIcon::Icon(IconName::Download),
                message: ui_text::text!(
                    "Checking for updates to {servers}...",
                    servers = checking_for_update.iter().map(|name| name.as_ref()).fold(
                        String::new(),
                        |mut acc, s| {
                            if !acc.is_empty() {
                                acc.push_str(", ");
                            }
                            acc.push_str(s);
                            acc
                        }
                    ),
                )
                .to_string(),
                on_click: Some(Arc::new(move |this, window, cx| {
                    this.statuses
                        .retain(|status| !checking_for_update.contains(&status.name));
                    this.dismiss_message(&DismissMessage, window, cx)
                })),
                tooltip_message: None,
            });
        }

        if !failed.is_empty() {
            let servers = failed
                .iter()
                .map(|name| name.as_ref())
                .collect::<Vec<_>>()
                .join(", ");
            return Some(Content {
                failed_servers: Some(SharedString::from(servers.clone())),
                icon: ActivityIcon::Icon(IconName::XCircle),
                message: workspace::status_bar::language_server_error_text(&servers),
                on_click: Some(Arc::new(move |this, _window, cx| {
                    this.restart_failed_servers(&failed, cx)
                })),
                tooltip_message: Some(
                    ui_text::text!(
                        "Failed to run {servers}. Click to restart.",
                        servers = servers
                    )
                    .to_string(),
                ),
            });
        }

        // Show any formatting failure
        if let Some(failure) = self.project.read(cx).last_formatting_failure(cx) {
            return Some(Content {
                failed_servers: None,
                icon: ActivityIcon::Icon(IconName::Warning),
                message: ui_text::text!(
                    "Formatting failed: {failure}. Click to see logs.",
                    failure = failure
                )
                .to_string(),
                on_click: Some(Arc::new(|indicator, window, cx| {
                    indicator.project.update(cx, |project, cx| {
                        project.reset_last_formatting_failure(cx);
                    });
                    window.dispatch_action(Box::new(workspace::OpenLog), cx);
                })),
                tooltip_message: None,
            });
        }

        // Show any health messages for the language servers
        if let Some((server_name, health, message)) = health_messages.pop() {
            let with_health = |message: &str| match health {
                ServerHealth::Ok => format!("({server_name}) {message}"),
                ServerHealth::Warning => ui_text::text!(
                    "({server_name}) Warning: {message}",
                    server_name = server_name,
                    message = message
                )
                .to_string(),
                ServerHealth::Error => ui_text::text!(
                    "({server_name}) Error: {message}",
                    server_name = server_name,
                    message = message
                )
                .to_string(),
            };
            let single_line_message = message
                .lines()
                .filter_map(|line| {
                    let line = line.trim();
                    if line.is_empty() { None } else { Some(line) }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let mut altered_message = single_line_message != message;
            let truncated_message = truncate_and_trailoff(
                &single_line_message,
                MAX_MESSAGE_LEN.saturating_sub(with_health("").len()),
            );
            altered_message |= truncated_message != single_line_message;
            let final_message = with_health(&truncated_message);

            let tooltip_message = if altered_message {
                Some(with_health(&message))
            } else {
                None
            };

            return Some(Content {
                failed_servers: None,
                icon: ActivityIcon::Icon(IconName::Warning),
                message: final_message,
                tooltip_message,
                on_click: Some(Arc::new(move |activity_indicator, window, cx| {
                    if altered_message {
                        activity_indicator.show_error_message(&ShowErrorMessage, window, cx)
                    } else {
                        activity_indicator
                            .statuses
                            .retain(|status| status.name != server_name);
                        cx.notify();
                    }
                })),
            });
        }

        // Show any extension installation info.
        if let Some(extension_store) =
            ExtensionStore::try_global(cx).map(|extension_store| extension_store.read(cx))
            && let Some((extension_id, operation)) =
                extension_store.outstanding_operations().iter().next()
        {
            let (message, icon) = match operation {
                ExtensionOperation::Install => (
                    ui_text::text!(
                        "Installing {extension_id} extension…",
                        extension_id = extension_id
                    )
                    .to_string(),
                    ActivityIcon::Phase,
                ),
                ExtensionOperation::Upgrade => (
                    ui_text::text!(
                        "Updating {extension_id} extension…",
                        extension_id = extension_id
                    )
                    .to_string(),
                    ActivityIcon::Icon(IconName::Download),
                ),
                ExtensionOperation::Remove => (
                    ui_text::text!(
                        "Removing {extension_id} extension…",
                        extension_id = extension_id
                    )
                    .to_string(),
                    ActivityIcon::Phase,
                ),
            };

            return Some(Content {
                failed_servers: None,
                icon,
                message,
                on_click: Some(Arc::new(|this, window, cx| {
                    this.dismiss_message(&Default::default(), window, cx)
                })),
                tooltip_message: None,
            });
        }

        None
    }

    fn deferred_scan_content(&mut self, cx: &mut Context<Self>) -> Option<Content> {
        if !matches!(
            self.deferred_scan_message,
            DeferredScanMessage::Pending | DeferredScanMessage::Shown { .. }
        ) {
            return None;
        }
        if matches!(self.deferred_scan_message, DeferredScanMessage::Pending) {
            self.deferred_scan_message = DeferredScanMessage::Shown {
                _dismiss_timer: cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(DEFERRED_SCAN_MESSAGE_TIMEOUT)
                        .await;
                    this.update(cx, |this, cx| {
                        this.deferred_scan_message = DeferredScanMessage::Dismissed;
                        cx.notify();
                    })
                    .ok();
                }),
            };
        }
        Some(Content {
            failed_servers: None,
            icon: ActivityIcon::Icon(IconName::Info),
            message: ui_text::text!("Partial file index").to_string(),
            tooltip_message: Some(ui_text::text!("Directories outside of git repositories and deeper than the `file_scan_depth` setting will be indexed on demand.").to_string()),
            on_click: Some(Arc::new(|this, _, cx| {
                this.deferred_scan_message = DeferredScanMessage::Dismissed;
                cx.notify();
            })),
        })
    }
}

impl EventEmitter<Event> for ActivityIndicator {}

const MAX_MESSAGE_LEN: usize = 50;

impl Render for ActivityIndicator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let result = h_flex()
            .id("activity-indicator")
            .on_action(cx.listener(Self::show_error_message))
            .on_action(cx.listener(Self::dismiss_message));

        let Some(content) = self.content_to_render(cx) else {
            return result;
        };

        let activity_indicator = cx.entity().downgrade();
        let truncate_content = content.message.len() > MAX_MESSAGE_LEN;
        let has_click_handler = content.on_click.is_some();
        let message = if truncate_content {
            truncate_and_trailoff(&content.message, MAX_MESSAGE_LEN)
        } else {
            content.message.clone()
        };
        let item = match (&content.failed_servers, &content.icon) {
            (Some(servers), _) => status_bar::language_server_error_content(servers, cx),
            (None, ActivityIcon::Phase) => {
                status_bar::progress_content("activity-indicator-phase", message.clone(), None)
            }
            (None, ActivityIcon::Icon(icon_name)) => h_flex()
                .gap(status_bar::STATUS_ITEM_GAP)
                .child(
                    Icon::new(*icon_name)
                        .size(IconSize::Custom(rems_from_px(status_bar::STATUS_ICON_SIZE)))
                        .color(Color::Muted),
                )
                .child(message.clone())
                .into_any_element(),
        };

        result.child(
            PopoverMenu::new("activity-indicator-popover")
                .trigger(
                    ButtonLike::new("activity-indicator-trigger")
                        .size(ButtonSize::None)
                        .aria_label(message)
                        .tab_index(0isize)
                        .child(status_bar::status_item(cx).child(item))
                        .map(|button| {
                            if truncate_content {
                                button.tooltip(Tooltip::text(content.message))
                            } else {
                                button.when_some(
                                    content.tooltip_message,
                                    |this, tooltip_message| {
                                        this.tooltip(Tooltip::text(tooltip_message))
                                    },
                                )
                            }
                        })
                        .when_some(content.on_click, |this, handler| {
                            this.on_click(cx.listener(move |this, _, window, cx| {
                                handler(this, window, cx);
                            }))
                        }),
                )
                .anchor(gpui::Anchor::BottomLeft)
                .when(!has_click_handler, |this| {
                    this.menu(move |window, cx| {
                        let strong_this = activity_indicator.upgrade()?;
                        let mut has_cancellable_work = false;
                        let menu = ContextMenu::build(window, cx, |mut menu, _, cx| {
                            for work in strong_this.read(cx).pending_language_server_work(cx) {
                                let activity_indicator = activity_indicator.clone();
                                let mut title = work
                                    .progress
                                    .title
                                    .clone()
                                    .unwrap_or(work.progress_token.to_string());

                                if work.progress.is_cancellable {
                                    has_cancellable_work = true;
                                    let language_server_id = work.language_server_id;
                                    let token = work.progress_token.clone();
                                    let title = ui_text::text!("Cancel {title}", title = title);
                                    menu = menu.custom_entry(
                                        move |_, _| {
                                            h_flex()
                                                .w_full()
                                                .gap_1()
                                                .child(
                                                    Icon::new(IconName::Close)
                                                        .color(Color::Muted)
                                                        .size(IconSize::Small),
                                                )
                                                .child(Label::new(title.clone()))
                                                .into_any_element()
                                        },
                                        move |_, cx| {
                                            let token = token.clone();
                                            activity_indicator
                                                .update(cx, |activity_indicator, cx| {
                                                    activity_indicator.project.update(
                                                        cx,
                                                        |project, cx| {
                                                            project.cancel_language_server_work(
                                                                language_server_id,
                                                                Some(token),
                                                                cx,
                                                            );
                                                        },
                                                    );
                                                    activity_indicator.context_menu_handle.hide(cx);
                                                    cx.notify();
                                                })
                                                .ok();
                                        },
                                    );
                                } else {
                                    if let Some(progress_message) = work.progress.message.as_ref() {
                                        title.push_str(": ");
                                        title.push_str(progress_message);
                                    }

                                    menu = menu.label(title);
                                }
                            }
                            menu
                        });
                        has_cancellable_work.then_some(menu)
                    })
                }),
        )
    }
}

impl StatusItemView for ActivityIndicator {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        // Activity indicator auto-hides when there's no work to display.
        None
    }

    fn progress(&self, cx: &App) -> Option<StatusProgress> {
        let work = self.pending_language_server_work(cx).next()?;
        Some(progress_for_percentage(work.progress.percentage))
    }
}

fn progress_for_percentage(percentage: Option<usize>) -> StatusProgress {
    match percentage {
        Some(percentage) => StatusProgress::Determinate(percentage as f32 / 100.0),
        None => StatusProgress::Indeterminate,
    }
}

pub fn init(cx: &mut App) {
    workspace_spi::activate_contributions(
        "moon.activity_indicator.status",
        |effects, cx| {
            workspace_spi::register_status_item(
                effects,
                cx,
                40,
                workspace_spi::StatusSide::Left,
                ActivityIndicator::new,
            );
            workspace_spi::register_status_item(
                effects,
                cx,
                -10,
                workspace_spi::StatusSide::Left,
                |_, _, cx| cx.new(AgentRunIndicator::new),
            );
        },
        cx,
    );
}

const AGENT_RUN_REFRESH: Duration = Duration::from_secs(30);

/// "Claude · running 2m" in Harvest at the left of the status bar while an agent works.
pub struct AgentRunIndicator {
    started_at: HashMap<SessionHandle, Instant>,
    _subscriptions: Vec<gpui::Subscription>,
    _refresh: Task<()>,
}

impl AgentRunIndicator {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(directory) = agent_spi::session_directory(cx) {
            subscriptions.push(cx.subscribe(&directory, |_, _, _, cx| cx.notify()));
        }
        let refresh = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AGENT_RUN_REFRESH).await;
                let still_open = this.update(cx, |this, cx| {
                    if !this.started_at.is_empty() {
                        cx.notify();
                    }
                });
                if still_open.is_err() {
                    break;
                }
            }
        });
        Self {
            started_at: HashMap::default(),
            _subscriptions: subscriptions,
            _refresh: refresh,
        }
    }

    fn running_label(&mut self, cx: &App) -> Option<String> {
        let sessions = agent_spi::session_directory(cx)
            .map(|directory| directory.read(cx).0.sessions(cx))
            .unwrap_or_default();
        let working: Vec<_> = sessions
            .into_iter()
            .filter(|session| {
                matches!(
                    session.phase,
                    SessionPhase::Working | SessionPhase::WarmingUp
                )
            })
            .collect();
        self.started_at
            .retain(|handle, _| working.iter().any(|session| &session.handle == handle));
        let now = Instant::now();
        for session in &working {
            self.started_at.entry(session.handle.clone()).or_insert(now);
        }
        let longest = working
            .iter()
            .filter_map(|session| Some((session, *self.started_at.get(&session.handle)?)))
            .min_by_key(|(_, started_at)| *started_at)?;
        let registry = agent_spi::agent_registry(cx);
        let provider = registry.display_name(&longest.0.provider);
        Some(status_bar::agent_running_text(
            short_provider_name(&provider),
            now.saturating_duration_since(longest.1),
        ))
    }
}

/// The status bar names the provider by its first word: "Claude Code" becomes "Claude".
fn short_provider_name(provider: &str) -> &str {
    provider.split_whitespace().next().unwrap_or(provider)
}

impl Render for AgentRunIndicator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(label) = self.running_label(cx) else {
            return div().id("agent-run-indicator").into_any_element();
        };
        status_bar::status_item_button("agent-run-indicator", label.clone(), cx)
            .child(status_bar::agent_running_content(
                "agent-run-indicator-phase",
                label,
                None,
                cx,
            ))
            .tooltip(Tooltip::text(ui_text::text!("Open Orbit")))
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(moon_actions::agent::ToggleOrbit), cx)
            })
            .into_any_element()
    }
}

impl StatusItemView for AgentRunIndicator {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        // Shown only while an agent works.
        None
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn provider_short_names() {
        assert_eq!(short_provider_name("Claude Code"), "Claude");
        assert_eq!(short_provider_name("Codex"), "Codex");
        assert_eq!(short_provider_name(""), "");
    }

    #[test]
    fn progress_follows_the_server_percentage() {
        assert_eq!(progress_for_percentage(None), StatusProgress::Indeterminate);
        assert_eq!(
            progress_for_percentage(Some(40)),
            StatusProgress::Determinate(0.4)
        );
    }
}
