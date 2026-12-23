use std::{cell::RefCell, path::PathBuf, rc::Rc};

use agent_spi::{
    AgentProfileId, AgentSessionDirectory, ContextChip, Prompt, SessionDirectory,
    SessionDirectoryEvent, SessionHandle, SessionPhase, SessionSummary, SessionTarget,
    StartRefused, TurnRequest,
};
use gpui::{App, AppContext as _, Entity, Global, Subscription, WeakEntity, Window};
use moon_kernel::EffectScope;
use settings::Settings as _;
use util::ResultExt as _;
use workspace::MultiWorkspace;

use crate::{
    AgentChatSettings,
    agent_chat_settings::{AgentChatAgentKey, SessionLimitBehavior},
};

use super::{AgentStore, display_title};

struct ActiveDirectoryBridge {
    directory: WeakEntity<SessionDirectory>,
    _subscriptions: Vec<Subscription>,
}

impl Global for ActiveDirectoryBridge {}

pub(crate) fn create_session_directory(
    effects: &mut EffectScope,
    cx: &mut App,
) -> Entity<SessionDirectory> {
    let implementation = Rc::new(ChatSessionDirectory::global());
    let directory = cx.new(|_| SessionDirectory(implementation));
    let weak = directory.downgrade();
    let mut subscriptions = Vec::new();
    if let Some(store) = AgentStore::try_global(cx) {
        store.update(cx, |store, _| store.attach_directory(weak.clone()));
    }
    if let Some(changes) = agent_changes::agent_changes(cx) {
        subscriptions.push(subscribe_changes(&changes, weak.clone(), cx));
    }
    cx.set_global(ActiveDirectoryBridge {
        directory: weak,
        _subscriptions: subscriptions,
    });
    effects.effect(|cx| {
        if cx.has_global::<ActiveDirectoryBridge>() {
            cx.remove_global::<ActiveDirectoryBridge>();
        }
    });
    directory
}

pub(super) fn attach_global_store(store: &Entity<AgentStore>, cx: &mut App) {
    let Some(directory) = cx
        .try_global::<ActiveDirectoryBridge>()
        .and_then(|bridge| bridge.directory.upgrade())
    else {
        return;
    };
    store.update(cx, |store, _| store.attach_directory(directory.downgrade()));
}

#[cfg(test)]
pub(crate) fn session_directory_for_store(
    store: Entity<AgentStore>,
    project: Option<WeakEntity<project::Project>>,
    cx: &mut App,
) -> Entity<SessionDirectory> {
    let implementation = Rc::new(ChatSessionDirectory {
        explicit_store: Some(store.clone()),
        fallback_project: project,
        _subscriptions: RefCell::new(Vec::new()),
    });
    let directory = cx.new(|_| SessionDirectory(implementation.clone()));
    let weak = directory.downgrade();
    store.update(cx, |store, _| store.attach_directory(weak.clone()));
    if let Some(changes) = agent_changes::agent_changes(cx) {
        let changes_sub = subscribe_changes(&changes, weak, cx);
        implementation._subscriptions.borrow_mut().push(changes_sub);
    }
    directory
}

fn subscribe_changes(
    changes: &Entity<agent_changes::AgentChangeTracker>,
    directory: WeakEntity<SessionDirectory>,
    cx: &mut App,
) -> Subscription {
    cx.subscribe(changes, move |_changes, event, cx| {
        if matches!(
            event,
            agent_changes::ChangeEvent::HunksChanged { .. }
                | agent_changes::ChangeEvent::DecisionApplied { .. }
                | agent_changes::ChangeEvent::SessionSummary { .. }
        ) {
            workspace::notify_agent_activity_changed(cx);
            if let Some(directory) = directory.upgrade() {
                directory.update(cx, |_, cx| {
                    cx.emit(SessionDirectoryEvent::SessionsChanged);
                });
            }
        }
    })
}

struct ChatSessionDirectory {
    explicit_store: Option<Entity<AgentStore>>,
    fallback_project: Option<WeakEntity<project::Project>>,
    _subscriptions: RefCell<Vec<Subscription>>,
}

impl ChatSessionDirectory {
    fn global() -> Self {
        Self {
            explicit_store: None,
            fallback_project: None,
            _subscriptions: RefCell::new(Vec::new()),
        }
    }

    fn existing_store(&self, cx: &App) -> Option<Entity<AgentStore>> {
        self.explicit_store
            .clone()
            .or_else(|| AgentStore::try_global(cx))
    }

    fn resolve_project(&self, window: &Window, cx: &App) -> Option<Entity<project::Project>> {
        if let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
            let workspace = multi_workspace.read(cx).workspace().clone();
            return Some(workspace.read(cx).project().clone());
        }
        self.fallback_project.as_ref().and_then(WeakEntity::upgrade)
    }

    fn resolve_store(
        &self,
        project: &Entity<project::Project>,
        cx: &mut App,
    ) -> Entity<AgentStore> {
        if let Some(store) = self.existing_store(cx) {
            return store;
        }
        let languages = project.read(cx).languages().clone();
        AgentStore::global(languages, cx)
    }

    fn select_provider(requested: Option<&AgentProfileId>, cx: &App) -> Option<AgentProfileId> {
        if let Some(id) = requested {
            return is_provider_ready(id, cx).then(|| id.clone());
        }
        if let Some(candidate) = configured_default_agent(cx)
            && is_provider_ready(&candidate, cx)
        {
            return Some(candidate);
        }
        agent_spi::agent_registry(cx)
            .profile_ids()
            .into_iter()
            .find(|id| is_provider_ready(id, cx))
    }
}

pub(super) fn configured_default_agent(cx: &App) -> Option<AgentProfileId> {
    let name = AgentChatSettings::get_global(cx).default_agent.as_deref()?;
    Some(
        AgentChatSettings::from_setting_agent(&AgentChatAgentKey(name.to_string()))
            .unwrap_or_else(|| AgentProfileId::from(name.to_owned())),
    )
}

fn is_provider_ready(id: &AgentProfileId, cx: &App) -> bool {
    if !agent_spi::agent_registry(cx).contains(id) {
        return false;
    }
    match agent_spi::provider_status(cx) {
        Some(source) => source.status(id).is_ready(),
        None => true,
    }
}

fn compose_turn_prompt(text: &str, context: &[ContextChip]) -> Prompt {
    if context.is_empty() {
        return Prompt::from(text.to_string());
    }
    let mut lines = Vec::with_capacity(context.len());
    for chip in context {
        match chip {
            ContextChip::Selection { path, rows } => {
                lines.push(format!(
                    "[Selection {}:{}..{}]",
                    path.display(),
                    rows.start + 1,
                    rows.end
                ));
            }
            ContextChip::File { path } => {
                lines.push(format!("[File {}]", path.display()));
            }
            ContextChip::Symbol { path, name } => {
                lines.push(format!("[Symbol {} in {}]", name, path.display()));
            }
            _ => {}
        }
    }
    if lines.is_empty() {
        Prompt::from(text.to_string())
    } else if text.trim().is_empty() {
        Prompt::from(lines.join("\n"))
    } else {
        Prompt::from(format!("{}\n\n{text}", lines.join("\n")))
    }
}

impl AgentSessionDirectory for ChatSessionDirectory {
    fn start_turn(
        &self,
        request: TurnRequest,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<SessionHandle, StartRefused> {
        let Some(project) = self.resolve_project(window, cx) else {
            return Err(StartRefused::Restricted);
        };
        let worktrees = project.read(cx).worktree_store();
        if !project::trusted_worktrees::TrustedWorktrees::agents_allowed(&worktrees, cx) {
            return Err(StartRefused::Restricted);
        }
        let roots: Vec<PathBuf> = worktrees
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .collect();
        let cwd = match request.worktree {
            Some(requested) => {
                if !roots.is_empty() && !roots.iter().any(|root| requested.starts_with(root)) {
                    return Err(StartRefused::Restricted);
                }
                requested
            }
            None => roots
                .into_iter()
                .next()
                .unwrap_or_else(|| paths::home_dir().clone()),
        };

        let Some(provider) = Self::select_provider(request.provider.as_ref(), cx) else {
            return Err(StartRefused::NoProviderReady);
        };

        let store = self.resolve_store(&project, cx);
        let settings = AgentChatSettings::get_global(cx).clone();
        let mode = request.mode.unwrap_or(settings.default_mode);
        let prompt = compose_turn_prompt(&request.text, &request.context);
        let limit = settings.max_concurrent_sessions as usize;
        let active_count = store.read(cx).active_turn_count(cx);

        if active_count >= limit {
            return match settings.when_session_limit_reached {
                SessionLimitBehavior::Block => {
                    Err(StartRefused::ConcurrencyLimit { queued: false })
                }
                SessionLimitBehavior::Queue => {
                    let session = store.update(cx, |store, cx| {
                        let session = store.create_session(provider, cwd, cx);
                        session.update(cx, |session, cx| {
                            session.bind_native_project(&project);
                            session.set_agent_mode(mode, cx);
                            if !prompt.is_empty() {
                                session.enqueue(prompt, cx);
                            }
                        });
                        let id = session.read(cx).metadata().id.clone();
                        store.enqueue_session_start(id);
                        session
                    });
                    let _ = session;
                    Err(StartRefused::ConcurrencyLimit { queued: true })
                }
            };
        }

        let session = store.update(cx, |store, cx| {
            let session = store.create_session(provider, cwd, cx);
            session.update(cx, |session, cx| {
                session.bind_native_project(&project);
                session.set_agent_mode(mode, cx);
                session.send_admitted(prompt, cx);
            });
            session
        });
        let id = session.read(cx).metadata().id.clone();
        Ok(SessionHandle(id.into()))
    }

    fn default_agent(&self, cx: &App) -> Option<AgentProfileId> {
        Self::select_provider(None, cx)
    }

    fn sessions(&self, cx: &App) -> Vec<SessionSummary> {
        let Some(store) = self.existing_store(cx) else {
            return Vec::new();
        };
        let store = store.read(cx);
        store
            .sessions_metadata()
            .map(|metadata| {
                let phase = store
                    .loaded_session(&metadata.id)
                    .map(|session| session.read(cx).phase().clone())
                    .unwrap_or(SessionPhase::Ready);
                SessionSummary {
                    handle: SessionHandle(metadata.id.clone().into()),
                    provider: metadata.kind.clone(),
                    title: display_title(&metadata.title),
                    phase,
                    pending_review: AgentStore::pending_review_count(&metadata.id, cx),
                    finished_while_away: metadata.unseen,
                }
            })
            .collect()
    }

    fn working_session_count(&self, cx: &App) -> usize {
        self.existing_store(cx)
            .map(|store| store.read(cx).working_count(cx))
            .unwrap_or(0)
    }

    fn send_message(&self, session: &SessionHandle, text: String, cx: &mut App) {
        let Some(store) = self.existing_store(cx) else {
            return;
        };
        let loaded = store.read(cx).loaded_session(session.0.as_ref());
        if let Some(loaded) = loaded {
            loaded.update(cx, |session, cx| session.send_message(text, cx));
            return;
        }
        let id = session.0.clone();
        let opening = store.update(cx, |store, cx| store.open_session(id.as_ref(), cx));
        cx.spawn(async move |cx| {
            if let Ok(loaded) = opening.await {
                loaded.update(cx, |session, cx| session.send_message(text, cx));
            }
        })
        .detach();
    }

    fn focus(&self, target: SessionTarget, window: &mut Window, cx: &mut App) {
        let (handle, tool_use_id) = match target {
            SessionTarget::Session(handle) => (handle, None),
            SessionTarget::ToolRow {
                session,
                tool_use_id,
            } => (session, Some(tool_use_id)),
            _ => return,
        };
        let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() else {
            return;
        };
        let explicit_store = self.explicit_store.clone();
        window.defer(cx, move |window, cx| {
            let workspace = multi_workspace.read(cx).workspace().clone();
            let store = explicit_store
                .or_else(|| AgentStore::try_global(cx))
                .unwrap_or_else(|| {
                    let languages = workspace.read(cx).app_state().languages.clone();
                    AgentStore::global(languages, cx)
                });
            if let Some(loaded) = store.read(cx).loaded_session(handle.0.as_ref()) {
                workspace.update(cx, |workspace, cx| {
                    crate::agent_panel::open_chat(workspace, loaded, window, cx);
                });
                if let Some(tool_use_id) = tool_use_id {
                    window.dispatch_action(
                        Box::new(moon_actions::agent::FocusToolRow {
                            session_id: handle.0.to_string(),
                            tool_use_id,
                        }),
                        cx,
                    );
                }
                return;
            }
            let opening = store.update(cx, |store, cx| store.open_session(handle.0.as_ref(), cx));
            let weak_workspace = workspace.downgrade();
            window
                .spawn(cx, async move |cx| {
                    if let Ok(loaded) = opening.await {
                        weak_workspace
                            .update_in(cx, |workspace, window, cx| {
                                crate::agent_panel::open_chat(workspace, loaded, window, cx);
                                if let Some(tool_use_id) = tool_use_id {
                                    window.dispatch_action(
                                        Box::new(moon_actions::agent::FocusToolRow {
                                            session_id: handle.0.to_string(),
                                            tool_use_id,
                                        }),
                                        cx,
                                    );
                                }
                            })
                            .log_err();
                    }
                })
                .detach();
        });
    }

    fn phase(&self, session: &SessionHandle, cx: &App) -> Option<SessionPhase> {
        let store = self.existing_store(cx)?;
        let store = store.read(cx);
        if let Some(loaded) = store.loaded_session(session.0.as_ref()) {
            return Some(loaded.read(cx).phase().clone());
        }
        store
            .sessions_metadata()
            .any(|metadata| metadata.id == session.0.as_ref())
            .then_some(SessionPhase::Ready)
    }
}
