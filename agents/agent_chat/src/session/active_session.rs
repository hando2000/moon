use std::{
    ops::ControlFlow,
    sync::Arc,
    time::{Duration, Instant},
};

use agent_harness::{
    AgentCapabilities, AgentEvent, AgentProfileId, CancellationToken, DoneStatus, Harness,
    HarnessError, PermissionMode, RunControls, RunRequest, SlashCommand, Steer, SteerMessage,
    UserInputAnswer, UserInputQuestion,
};
use agent_spi::{
    AgentLoop, ContextSnapshot, Prompt, QueuedMessage, RunSettings, SavedTranscript,
    SessionEnvironment, SessionMetadata, SessionStorageBackend, ToolStatus,
};
use collections::HashMap;
use futures::StreamExt as _;
use gpui::{App, Context, EventEmitter, SharedString, Task, TaskExt as _};
use language::LanguageRegistry;
use settings::Settings as _;
use util::ResultExt as _;

#[cfg(all(target_os = "macos", not(test)))]
use gpui::AppContext as _;

use crate::AgentChatSettings;

use super::{
    IDLE_RECHECK_INTERVAL, KEEPS_LIMITS_NOTICE, RUN_INPUT_BATCH, STOP_IN_PLACE_TIMEOUT,
    attachment_paths,
    conversation::{RejectReasons, RewoundConversation, saved_reject_reasons},
    store::spawn_agent_work,
    title_from,
    transcript::{
        BackgroundTask, Entry, PendingQuestion, Subagent, ToolEntry, Transcript,
        agent_stopped_waiting, changes_nothing,
    },
    turn_settings,
};

pub(crate) enum RunInput {
    Event(Result<AgentEvent, HarnessError>),
    Question {
        questions: Vec<UserInputQuestion>,
        responder: tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
    },
    Ended,
}

pub(super) struct PendingSave {
    pub(super) due: Instant,
    pub(super) _timer: Task<()>,
}

pub(super) enum IdleCheck {
    Busy,
    Wait(Duration),
    Unneeded,
}

#[derive(Clone, PartialEq)]
pub(super) struct ListedState {
    pub(super) phase: agent_spi::SessionPhase,
    pub(super) working: bool,
    pub(super) needs_input: bool,
    pub(super) deleted: bool,
}

pub(crate) struct ActiveRun {
    pub(crate) steering: tokio::sync::mpsc::Sender<Steer>,
    pub(crate) interrupt: CancellationToken,
    pub(crate) stopping_turn: bool,
    pub(crate) stop_acknowledged: Option<tokio::sync::oneshot::Receiver<()>>,
    pub(crate) stop_timeout: Option<Task<()>>,
    pub(crate) permission: tokio::sync::watch::Sender<PermissionMode>,
    pub(super) starting_turn: Option<StartingTurn>,
    pub(crate) _events: Task<()>,
}

/// Messages for an idle agent, held until the files are saved as they were before its next turn.
pub(super) struct StartingTurn {
    number: u64,
    prompts: Vec<Prompt>,
}

impl ActiveRun {
    pub(super) fn stopping(&self) -> bool {
        self.stopping_turn || self.interrupt.is_cancelled()
    }

    /// Whether a requested stop left the agent running. An agent that didn't say so is ending.
    pub(super) fn settle_stop(&mut self) -> bool {
        if !std::mem::take(&mut self.stopping_turn) {
            return false;
        }
        self.stop_timeout = None;
        let acknowledged = self
            .stop_acknowledged
            .take()
            .is_some_and(|mut acknowledged| acknowledged.try_recv().is_ok());
        let in_place = acknowledged && !self.interrupt.is_cancelled();
        if !in_place {
            self.interrupt.cancel();
        }
        in_place
    }
}

pub enum SessionEvent {
    MetadataChanged,
    SettingsChanged,
    PhaseChanged(agent_spi::SessionPhase),
    Finished { errored: bool },
    NeedsInput,
    CommandsReported(Vec<SlashCommand>),
}

pub struct AgentSession {
    pub(super) storage: Arc<dyn SessionStorageBackend>,
    pub(super) working_since: Option<Instant>,
    pub(super) run_failed: bool,
    pub(super) harness: Arc<dyn Harness>,
    pub(super) agent_loop: Arc<dyn AgentLoop>,
    project: Option<gpui::WeakEntity<project::Project>>,
    native_project: Option<gpui::WeakEntity<project::Project>>,
    pub(super) native_sandbox: Option<Arc<agent_spi::SandboxSelection>>,
    pub(super) capabilities: AgentCapabilities,
    pub(super) display_name: SharedString,
    pub(super) restart_on_next_send: bool,
    pub(super) unsent_settings: bool,
    pub(super) runs_started: u64,
    pub(super) native_fork_prompt: Option<Prompt>,
    pub(super) native_fork_failed: bool,
    pub(super) native_fork_errors: Vec<String>,
    pub(super) metadata: SessionMetadata,
    pub(super) transcript: Transcript,
    pub(super) subagents: HashMap<String, Subagent>,
    pub(super) phase: agent_spi::SessionPhase,
    pub(super) agent_mode: agent_spi::AgentMode,
    store: Option<gpui::WeakEntity<super::store::AgentStore>>,
    rate_limit_timer: Option<Task<()>>,
    pub(super) tracked_turn: Option<(
        gpui::Entity<agent_changes::AgentChangeTracker>,
        agent_changes::TurnId,
        agent_changes::SessionKey,
    )>,
    followups_started: u64,
    pub(super) working: bool,
    pub(super) compacting: bool,
    pub(super) background_tasks: Vec<BackgroundTask>,
    pub(super) known_tasks: HashMap<String, BackgroundTask>,
    pub(super) run: Option<ActiveRun>,
    pub(super) prompt_after_stop: Option<Prompt>,
    /// Where the first message in `prompt_after_stop` is in the transcript.
    pub(super) parked_prompt_entry: Option<usize>,
    /// The last conversation rewind, until the next message.
    pub(super) rewound: Option<RewoundConversation>,
    pub(super) reject_reasons: RejectReasons,
    pub(super) user_stopped: bool,
    pub(super) turn_prompts: usize,
    pub(super) turn_prompt_id: Option<String>,
    pub(super) editable_prompt: Option<String>,
    pub(super) queue: Vec<QueuedMessage>,
    pub(super) next_queue_id: u64,
    pub(super) editing_queued: Option<u64>,
    pub(super) deleted: bool,
    pub(crate) approvals: Vec<super::approval::Approval>,
    pub(super) pending_questions: Vec<PendingQuestion>,
    pub(super) noticed_auto_unavailable: bool,
    /// The last turn stopped at its step limit, and nothing was sent since.
    pub(super) step_budget_reached: bool,
    pub(super) languages: Arc<LanguageRegistry>,
    pub(super) save_task: Task<()>,
    pub(super) pending_entries_save: Option<PendingSave>,
    pub(super) unfinished_writes: Arc<()>,
    pub(super) active_at: Instant,
}

/// A tool an extension adds never replaces one Moon provides under the same name.
fn add_extension_tools(environment: &mut SessionEnvironment, cx: &App) {
    for (id, tool) in agent_spi::agent_tool_registry(cx).all() {
        let name = tool.definition().name;
        let taken = environment
            .tools
            .iter()
            .any(|existing| existing.definition().name == name);
        if taken {
            log::warn!(
                "skipping tool {} from {}, because the model name {name} is already in use",
                id.name,
                id.owner
            );
        } else {
            environment.tools.push(tool);
        }
    }
}

impl EventEmitter<SessionEvent> for AgentSession {}

pub(super) const SESSION_LIMIT_NOTICE: &str =
    "The session limit is full, so this message was not sent.";

impl AgentSession {
    pub(super) fn new(
        storage: Arc<dyn SessionStorageBackend>,
        harness: Arc<dyn Harness>,
        agent_loop: Arc<dyn AgentLoop>,
        metadata: SessionMetadata,
        saved: SavedTranscript,
        languages: Arc<LanguageRegistry>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (entries, saved_subagents, saved_queue) = match saved {
            SavedTranscript::Current {
                entries,
                subagents,
                queue,
            } => (entries, subagents, queue),
            SavedTranscript::EntriesOnly(entries) => (entries, Vec::new(), Vec::new()),
        };
        let transcript = Transcript::load(entries, &languages, cx);
        let subagents = saved_subagents
            .into_iter()
            .map(|saved| {
                let subagent = Subagent {
                    transcript: Transcript::load(saved.entries, &languages, cx),
                    status: Some(saved.status.unwrap_or(DoneStatus::Interrupted)),
                    started_at: Instant::now(),
                };
                (saved.id, subagent)
            })
            .collect();
        let registry = agent_spi::agent_registry(cx);
        let capabilities = registry.capabilities(&metadata.kind);
        let display_name = registry.display_name(&metadata.kind);
        let changes = agent_spi::ensure_agent_registry_changes(cx);
        cx.observe(&changes, |this, _, cx| {
            let registry = agent_spi::agent_registry(cx);
            if registry.contains(&this.metadata.kind) {
                this.capabilities = registry.capabilities(&this.metadata.kind);
                this.display_name = registry.display_name(&this.metadata.kind);
                if let Some(harness) = registry.instantiate_harness(&this.metadata.kind) {
                    this.agent_loop =
                        registry.instantiate_loop(&this.metadata.kind, harness.clone());
                    this.harness = harness;
                    if let Some(rewound) = &mut this.rewound {
                        rewound.agent_loop = this.agent_loop.clone();
                    }
                }
            }
        })
        .detach();
        if let Some(trusted) = project::trusted_worktrees::TrustedWorktrees::try_get_global(cx) {
            cx.subscribe(&trusted, |this, _, _, cx| {
                this.sync_trust(cx);
            })
            .detach();
        }
        let agent_mode = metadata.agent_mode;
        Self {
            storage,
            working_since: None,
            run_failed: false,
            harness,
            agent_loop,
            project: None,
            native_project: None,
            native_sandbox: None,
            capabilities,
            display_name,
            restart_on_next_send: false,
            unsent_settings: false,
            runs_started: 0,
            native_fork_prompt: None,
            native_fork_failed: false,
            native_fork_errors: Vec::new(),
            metadata,
            transcript,
            subagents,
            phase: agent_spi::SessionPhase::Ready,
            agent_mode,
            store: None,
            rate_limit_timer: None,
            tracked_turn: None,
            followups_started: 0,
            working: false,
            compacting: false,
            background_tasks: Vec::new(),
            known_tasks: HashMap::default(),
            run: None,
            prompt_after_stop: None,
            parked_prompt_entry: None,
            rewound: None,
            reject_reasons: RejectReasons::default(),
            user_stopped: false,
            turn_prompts: 0,
            turn_prompt_id: None,
            editable_prompt: None,
            queue: saved_queue
                .into_iter()
                .enumerate()
                .map(|(index, prompt)| QueuedMessage {
                    id: index as u64,
                    prompt: prompt.into(),
                })
                .collect(),
            next_queue_id: u64::MAX / 2,
            editing_queued: None,
            deleted: false,
            approvals: Vec::new(),
            pending_questions: Vec::new(),
            noticed_auto_unavailable: false,
            step_budget_reached: false,
            languages,
            save_task: Task::ready(()),
            pending_entries_save: None,
            unfinished_writes: Arc::new(()),
            active_at: Instant::now(),
        }
    }

    pub fn metadata(&self) -> &SessionMetadata {
        &self.metadata
    }

    pub fn kind(&self) -> &AgentProfileId {
        &self.metadata.kind
    }

    pub(crate) fn provider_registered(&self, cx: &App) -> bool {
        agent_spi::agent_registry(cx).contains(self.kind())
    }

    pub fn entries(&self) -> &[Entry] {
        &self.transcript.entries
    }

    pub fn subagent(&self, id: &str) -> Option<&Subagent> {
        self.subagents.get(id)
    }

    pub fn subagent_running(&self, id: &str) -> bool {
        let Some(subagent) = self.subagents.get(id) else {
            return false;
        };
        let spawn_running = std::iter::once(&self.transcript)
            .chain(self.subagents.values().map(|subagent| &subagent.transcript))
            .find_map(|transcript| transcript.tool(id))
            .is_some_and(|tool| tool.status == ToolStatus::Running);
        let backgrounded = self
            .background_tasks
            .iter()
            .chain(self.known_tasks.values())
            .any(|task| task.tool_use_id.as_deref() == Some(id));
        subagent.status.is_none()
            && self.run.is_some()
            && (spawn_running || backgrounded || self.working)
    }

    pub fn mark_seen(&mut self, cx: &mut Context<Self>) {
        if self.metadata.unseen {
            self.metadata.unseen = false;
            self.save_metadata(cx);
            cx.dismiss_system_notification(&self.metadata.id);
        }
    }

    pub fn update_metadata(
        &mut self,
        change: impl FnOnce(&mut SessionMetadata),
        cx: &mut Context<Self>,
    ) {
        change(&mut self.metadata);
        self.save_metadata(cx);
        cx.notify();
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    pub fn is_working(&self) -> bool {
        self.working
    }

    pub fn phase(&self) -> &agent_spi::SessionPhase {
        &self.phase
    }

    pub fn agent_mode(&self) -> agent_spi::AgentMode {
        self.agent_mode
    }

    pub fn set_agent_mode(&mut self, mode: agent_spi::AgentMode, cx: &mut Context<Self>) {
        if self.agent_mode == mode && self.metadata.agent_mode == mode {
            return;
        }
        self.agent_mode = mode;
        self.metadata.agent_mode = mode;
        self.save_metadata(cx);
        cx.notify();
    }

    pub(super) fn attach_store(&mut self, store: gpui::WeakEntity<super::store::AgentStore>) {
        self.store = Some(store);
    }

    /// Stops the current turn without clearing the message that [`send_message`] parks on it.
    /// `stop` drops `prompt_after_stop`, so ⌘↵ must interrupt first and then send (D-31).
    pub fn interrupt_for_send(&mut self, cx: &mut Context<Self>) {
        if self.working && self.run.as_ref().is_some_and(|run| !run.stopping()) {
            self.user_stopped = false;
            self.interrupt_run(cx);
        }
    }

    pub(super) fn apply_phase_event(
        &mut self,
        event: super::phase::PhaseEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(next) = super::phase::transition(&self.phase, event) else {
            return false;
        };
        self.set_phase(next, cx);
        true
    }

    fn set_phase(&mut self, next: agent_spi::SessionPhase, cx: &mut Context<Self>) {
        if self.phase == next {
            return;
        }
        self.phase = next.clone();
        self.rate_limit_timer = None;
        if let agent_spi::SessionPhase::RateLimited { until: Some(until) } = &self.phase {
            let delay = (*until - chrono::Utc::now())
                .to_std()
                .unwrap_or(Duration::ZERO);
            self.rate_limit_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                this.update(cx, |this, cx| this.retry_after_rate_limit(cx))
                    .log_err();
            }));
        }
        #[cfg(all(target_os = "macos", not(test)))]
        if matches!(next, agent_spi::SessionPhase::Offline { .. }) {
            self.rate_limit_timer = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    // Check the local routing table without sending a probe or replaying a failed turn.
                    let reachable = cx
                        .background_spawn(async {
                            smol::process::Command::new("/usr/sbin/scutil")
                                .args(["-r", "0.0.0.0"])
                                .output()
                                .await
                                .map(|output| {
                                    output.status.success()
                                        && output.stdout.starts_with(b"Reachable")
                                })
                        })
                        .await;
                    match reachable {
                        Ok(false) => continue,
                        Ok(true) => {
                            this.update(cx, |session, cx| session.mark_online(cx))
                                .log_err();
                        }
                        Err(error) => log::warn!("Failed to check network route: {error}"),
                    }
                    break;
                }
            }));
        }
        cx.emit(SessionEvent::PhaseChanged(next));
        cx.notify();
    }

    pub fn sync_trust(&mut self, cx: &mut Context<Self>) {
        if self.project.is_none() {
            return;
        }
        if self.project_is_trusted(cx) {
            self.apply_phase_event(super::phase::PhaseEvent::Trust, cx);
        } else {
            self.apply_phase_event(super::phase::PhaseEvent::Restrict, cx);
        }
    }

    pub fn retry_after_rate_limit(&mut self, cx: &mut Context<Self>) {
        if self.apply_phase_event(super::phase::PhaseEvent::Retry, cx) {
            self.send_next_queued(cx);
        }
    }

    pub fn mark_authenticated(&mut self, cx: &mut Context<Self>) {
        if self.apply_phase_event(super::phase::PhaseEvent::Authenticated, cx) {
            self.send_next_queued(cx);
        }
    }

    pub fn mark_offline(&mut self, cx: &mut Context<Self>) {
        self.apply_phase_event(super::phase::PhaseEvent::Disconnect, cx);
    }

    pub fn mark_online(&mut self, cx: &mut Context<Self>) {
        if self.apply_phase_event(super::phase::PhaseEvent::Reconnect, cx) {
            self.send_next_queued(cx);
        }
    }

    pub fn resume_after_crash(
        &mut self,
        prompt: impl Into<Prompt>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(self.phase, agent_spi::SessionPhase::Crashed { .. })
            || self.deleted
            || !self.provider_registered(cx)
        {
            return false;
        }
        let mut prompt = prompt.into();
        prompt.text = prompt.text.trim().to_string();
        if prompt.is_empty() {
            return false;
        }
        if !self.project_is_trusted(cx) {
            self.user_stopped = true;
            self.fail_run("Agents are paused in Restricted mode".to_string(), cx);
            return false;
        }
        if !self.apply_phase_event(super::phase::PhaseEvent::Resume, cx) {
            return false;
        }
        self.user_stopped = false;
        self.editable_prompt = None;
        self.transcript.push_user(
            prompt.text.clone(),
            prompt.attachments.clone(),
            prompt.skills.clone(),
        );
        self.working = true;
        self.working_since = Some(Instant::now());
        self.run_failed = false;
        self.metadata.outcome = None;
        self.touch(cx);
        self.start_run(prompt, cx);
        true
    }

    /// The branch the next message is sent on, saved with it.
    pub(crate) fn set_branch(&mut self, branch: Option<String>) {
        if branch.is_some() {
            self.metadata.branch = branch;
        }
    }

    pub fn start_fresh_with_summary(&mut self, summary: String, cx: &mut Context<Self>) -> bool {
        let summary = summary.trim().to_string();
        if !matches!(self.phase, agent_spi::SessionPhase::Crashed { .. })
            || summary.is_empty()
            || self.deleted
            || !self.provider_registered(cx)
        {
            return false;
        }
        if !self.project_is_trusted(cx) {
            self.user_stopped = true;
            self.fail_run("Agents are paused in Restricted mode".to_string(), cx);
            return false;
        }
        if !self.apply_phase_event(super::phase::PhaseEvent::StartFresh, cx) {
            return false;
        }
        self.finish_tracked_turn(agent_changes::TurnEnd::Interrupted, cx);
        self.run = None;
        self.metadata.native_session_id = None;
        self.metadata.fork_source = None;
        self.metadata.fork_context = None;
        let prompt = Prompt::from(summary);
        self.user_stopped = false;
        self.editable_prompt = None;
        self.transcript.push_user(
            prompt.text.clone(),
            prompt.attachments.clone(),
            prompt.skills.clone(),
        );
        self.working = true;
        self.working_since = Some(Instant::now());
        self.run_failed = false;
        self.metadata.outcome = None;
        self.touch(cx);
        self.start_run(prompt, cx);
        true
    }

    pub(super) fn listed_state(&self) -> ListedState {
        ListedState {
            phase: self.phase.clone(),
            working: self.working,
            needs_input: self.needs_input(),
            deleted: self.deleted,
        }
    }

    fn has_unsaved_changes(&self) -> bool {
        self.pending_entries_save.is_some() || Arc::strong_count(&self.unfinished_writes) > 1
    }

    pub(super) fn must_stay_loaded(&self) -> bool {
        self.run.is_some()
            || self.working
            || self.phase != agent_spi::SessionPhase::Ready
            || self.has_unsaved_changes()
    }

    fn run_is_quiet(&self) -> bool {
        self.run.as_ref().is_some_and(|run| !run.stopping())
            && !self.working
            && self.pending_questions.is_empty()
            && self.background_tasks.is_empty()
            && self.known_tasks.is_empty()
            && self.queue.is_empty()
            && self.prompt_after_stop.is_none()
            && self.metadata.native_session_id.is_some()
    }

    pub(super) fn release_when_idle(
        &mut self,
        idle_for: Duration,
        cx: &mut Context<Self>,
    ) -> IdleCheck {
        if self.working {
            return IdleCheck::Busy;
        }
        let remaining = idle_for.saturating_sub(self.active_at.elapsed());
        if !remaining.is_zero() {
            return IdleCheck::Wait(remaining);
        }
        if self.run_is_quiet() {
            self.finish_tracked_turn(agent_changes::TurnEnd::Interrupted, cx);
            self.run = None;
            cx.notify();
        }
        if self.must_stay_loaded() {
            IdleCheck::Wait(IDLE_RECHECK_INTERVAL)
        } else {
            IdleCheck::Unneeded
        }
    }

    pub(super) fn agent_activity(&self) -> Option<workspace::AgentActivity> {
        self.agent_activity_with_review(0)
    }

    pub(super) fn agent_activity_with_review(
        &self,
        pending_review: u32,
    ) -> Option<workspace::AgentActivity> {
        if self.deleted {
            None
        } else if matches!(self.phase, agent_spi::SessionPhase::WaitingInput)
            || !self.pending_questions.is_empty()
        {
            Some(workspace::AgentActivity::NeedsInput)
        } else if matches!(self.phase, agent_spi::SessionPhase::Crashed { .. }) {
            Some(workspace::AgentActivity::Error)
        } else if matches!(self.phase, agent_spi::SessionPhase::NeedsAuth) {
            Some(workspace::AgentActivity::SignIn)
        } else if matches!(
            self.phase,
            agent_spi::SessionPhase::WarmingUp | agent_spi::SessionPhase::Working
        ) || self.working
        {
            Some(workspace::AgentActivity::Working)
        } else if pending_review > 0 {
            Some(workspace::AgentActivity::ToReview(pending_review))
        } else {
            None
        }
    }

    fn auto_compact_tokens(&self, cx: &App) -> Option<u64> {
        let limit = AgentChatSettings::get_global(cx).auto_compact_tokens?;
        let window = self.metadata.context.and_then(|context| context.window);
        Some(
            match (
                self.capabilities.caps_auto_compact_to_context_window,
                window,
            ) {
                (true, Some(window)) if window > 0 => limit.min(window * 9 / 10),
                _ => limit,
            },
        )
    }

    pub fn background_tasks(&self) -> &[BackgroundTask] {
        &self.background_tasks
    }

    pub fn tool_entry(&self, id: &str) -> Option<&ToolEntry> {
        std::iter::once(&self.transcript)
            .chain(self.subagents.values().map(|subagent| &subagent.transcript))
            .find_map(|transcript| transcript.tool(id))
    }

    /// Whether the agent can pick up where the step limit stopped it.
    pub fn can_continue_after_step_budget(&self) -> bool {
        self.step_budget_reached && !self.working && self.queue.is_empty()
    }

    /// Names this session in the ledger of changes and turns.
    pub(crate) fn change_session_key(&self) -> agent_changes::SessionKey {
        agent_changes::SessionKey {
            session_id: self.metadata.id.clone().into(),
            provider: self.metadata.kind.clone(),
            label: self.display_name.clone(),
        }
    }

    /// Whether Moon runs this agent's loop itself, and so measures its turns.
    pub fn is_native(&self) -> bool {
        self.native_sandbox.is_some()
    }

    pub fn is_compacting(&self) -> bool {
        self.working && self.compacting
    }

    pub fn can_steer(&self, prompt: &Prompt) -> bool {
        self.working
            && (self.capabilities.steers_slash_commands
                || agent_harness::leading_command(&prompt.text).is_none())
    }

    pub(crate) fn last_run_started(&self) -> Option<Instant> {
        self.working_since
    }

    #[cfg(test)]
    pub(crate) fn set_last_run_started_for_test(&mut self, started: Option<Instant>) {
        self.working_since = started;
    }

    pub fn working_since(&self) -> Option<Instant> {
        self.working.then_some(self.working_since).flatten()
    }

    pub fn run_failed(&self) -> bool {
        self.run_failed
    }

    /// Whether the agent waits on the person: a question or an approval.
    pub(crate) fn needs_input(&self) -> bool {
        !self.pending_questions.is_empty() || !self.approvals.is_empty()
    }

    pub fn pending_questions(&self) -> &[PendingQuestion] {
        &self.pending_questions
    }

    pub fn settings(&self) -> &RunSettings {
        &self.metadata.settings
    }

    pub fn context(&self) -> Option<ContextSnapshot> {
        self.metadata.context
    }

    /// Model and effort are launch flags: a change takes effect by resuming in a new process.
    pub fn update_settings(
        &mut self,
        change: impl FnOnce(&mut RunSettings),
        cx: &mut Context<Self>,
    ) {
        if self.change_settings(change, cx) {
            cx.emit(SessionEvent::SettingsChanged);
        }
    }

    /// Like `update_settings`, but not remembered as the default for new chats.
    pub fn pin_settings(&mut self, change: impl FnOnce(&mut RunSettings), cx: &mut Context<Self>) {
        let (restart_on_next_send, unsent_settings) =
            (self.restart_on_next_send, self.unsent_settings);
        self.change_settings(change, cx);
        self.restart_on_next_send = restart_on_next_send;
        self.unsent_settings = unsent_settings;
    }

    fn change_settings(
        &mut self,
        change: impl FnOnce(&mut RunSettings),
        cx: &mut Context<Self>,
    ) -> bool {
        let before = self.metadata.settings.clone();
        change(&mut self.metadata.settings);
        if self.metadata.settings == before {
            return false;
        }
        let permission = self.metadata.settings.permission;
        if permission != before.permission {
            self.apply_permission_now(permission, cx);
        }
        let (old, new) = (
            turn_settings(&before),
            turn_settings(&self.metadata.settings),
        );
        let compaction_limit_is_stale =
            self.capabilities.restarts_on_model_change_when_auto_compact
                && old.model != new.model
                && AgentChatSettings::get_global(cx)
                    .auto_compact_tokens
                    .is_some();
        if self.run.is_none() {
            self.restart_on_next_send = false;
            self.unsent_settings = false;
        } else if old != new
            && permission == before.permission
            && !compaction_limit_is_stale
            && self.harness.applies_settings_live(&old, &new)
        {
            self.unsent_settings = true;
        } else {
            self.restart_on_next_send = true;
        }
        self.save_metadata(cx);
        cx.notify();
        true
    }

    pub fn queue(&self) -> &[QueuedMessage] {
        &self.queue
    }

    pub fn send_message(&mut self, prompt: impl Into<Prompt>, cx: &mut Context<Self>) {
        self.dispatch_prompt(prompt.into(), true, cx);
    }

    /// A turn [`crate::session::directory`] already admitted under the concurrent-session cap.
    pub(super) fn send_admitted(&mut self, prompt: impl Into<Prompt>, cx: &mut Context<Self>) {
        self.dispatch_prompt(prompt.into(), false, cx);
    }

    fn dispatch_prompt(&mut self, mut prompt: Prompt, enforce_limit: bool, cx: &mut Context<Self>) {
        prompt.text = prompt.text.trim().to_string();
        if prompt.is_empty() || self.deleted || !self.provider_registered(cx) {
            return;
        }
        if matches!(self.phase, agent_spi::SessionPhase::Offline { .. }) {
            self.enqueue(prompt, cx);
            return;
        }
        let stopping = self.run.as_ref().is_some_and(ActiveRun::stopping);
        if self.counts_as_active_turn() && self.working && self.run.is_some() && !stopping {
            if AgentChatSettings::get_global(cx).steer_while_working {
                self.deliver(prompt, cx);
            } else {
                self.enqueue(prompt, cx);
            }
            return;
        }
        if enforce_limit && !self.counts_as_active_turn() {
            match self.limit_when_full(cx) {
                Some(crate::agent_chat_settings::SessionLimitBehavior::Queue) => {
                    self.enqueue(prompt, cx);
                    self.queue_session_start(cx);
                    return;
                }
                Some(crate::agent_chat_settings::SessionLimitBehavior::Block) => {
                    self.push_notice(SESSION_LIMIT_NOTICE.to_string(), false, cx);
                    return;
                }
                None => {}
            }
        }
        if !stopping && self.has_sendable_queued() {
            self.enqueue(prompt, cx);
            if let Some(next) = self.take_next_queued() {
                self.deliver(next.prompt, cx);
            }
            return;
        }
        self.deliver(prompt, cx);
    }

    fn counts_as_active_turn(&self) -> bool {
        !self.is_deleted()
            && (self.is_working()
                || matches!(
                    self.phase,
                    agent_spi::SessionPhase::WarmingUp
                        | agent_spi::SessionPhase::Working
                        | agent_spi::SessionPhase::WaitingInput
                ))
    }

    /// `None` when this session may start a turn. The store read skips this session: `send_message`
    /// already holds it, and a session that is not an active turn is not part of the count.
    fn limit_when_full(
        &self,
        cx: &App,
    ) -> Option<crate::agent_chat_settings::SessionLimitBehavior> {
        let store = self.store.as_ref().and_then(|store| store.upgrade())?;
        let settings = AgentChatSettings::get_global(cx);
        let limit = settings.max_concurrent_sessions as usize;
        let active = store
            .read(cx)
            .active_turn_count_except(&self.metadata.id, cx);
        if active < limit {
            return None;
        }
        Some(settings.when_session_limit_reached.clone())
    }

    fn queue_session_start(&self, cx: &mut App) {
        let Some(store) = self.store.as_ref().and_then(|store| store.upgrade()) else {
            return;
        };
        let id = self.metadata.id.clone();
        store.update(cx, |store, _| store.enqueue_session_start(id));
    }

    fn has_sendable_queued(&self) -> bool {
        self.queue
            .iter()
            .any(|queued| Some(queued.id) != self.editing_queued)
    }

    pub(super) fn take_next_queued(&mut self) -> Option<QueuedMessage> {
        let index = self
            .queue
            .iter()
            .position(|queued| Some(queued.id) != self.editing_queued)?;
        Some(self.queue.remove(index))
    }

    pub(super) fn enqueue(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        self.next_queue_id += 1;
        self.queue.push(QueuedMessage {
            id: self.next_queue_id,
            prompt,
        });
        self.save_entries_soon(cx);
        cx.notify();
    }

    fn take_queued(&mut self, id: u64) -> Option<(usize, Prompt)> {
        let index = self.queue.iter().position(|queued| queued.id == id)?;
        if self.editing_queued == Some(id) {
            self.editing_queued = None;
        }
        Some((index, self.queue.remove(index).prompt))
    }

    pub fn steer_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.provider_registered(cx)
            && let Some((_, prompt)) = self.take_queued(id)
        {
            self.deliver(prompt, cx);
        }
    }

    pub fn send_queued_now(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.provider_registered(cx) {
            return;
        }
        let Some((_, prompt)) = self.take_queued(id) else {
            return;
        };
        if self.working {
            self.interrupt_run(cx);
        }
        self.deliver(prompt, cx);
    }

    pub fn remove_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.take_queued(id).is_some() {
            self.save_entries_soon(cx);
            cx.notify();
        }
    }

    pub fn move_queued(&mut self, id: u64, to_index: usize, cx: &mut Context<Self>) {
        let Some(from) = self.queue.iter().position(|queued| queued.id == id) else {
            return;
        };
        let queued = self.queue.remove(from);
        let to_index = to_index.min(self.queue.len());
        self.queue.insert(to_index, queued);
        self.save_entries_soon(cx);
        cx.notify();
    }

    pub fn editing_queued(&self) -> Option<u64> {
        self.editing_queued
    }

    pub fn begin_queued_edit(&mut self, id: u64, cx: &mut Context<Self>) -> Option<Prompt> {
        let queued = self.queue.iter().find(|queued| queued.id == id)?;
        let prompt = queued.prompt.clone();
        self.editing_queued = Some(id);
        cx.notify();
        Some(prompt)
    }

    pub fn finish_queued_edit(&mut self, id: u64, edited: Option<Prompt>, cx: &mut Context<Self>) {
        if self.editing_queued == Some(id) {
            self.editing_queued = None;
        }
        if let Some(prompt) = edited.filter(|prompt| !prompt.is_empty()) {
            match self.queue.iter_mut().find(|queued| queued.id == id) {
                Some(queued) => queued.prompt = prompt,
                None => self.enqueue(prompt, cx),
            }
            self.save_entries_soon(cx);
        }
        cx.notify();
    }

    /// The last message, once the user stops its turn before the agent changed anything.
    pub fn editable_message(&self) -> Option<usize> {
        if self.editable_prompt.is_none() || self.working {
            return None;
        }
        let index = self.last_user_index()?;
        self.transcript
            .entries
            .get(index + 1..)
            .unwrap_or_default()
            .iter()
            .all(|entry| match entry {
                Entry::Tool(tool) => changes_nothing(&tool.call),
                _ => true,
            })
            .then_some(index)
    }

    pub fn edit_last_message(&mut self, cx: &mut Context<Self>) -> Option<Prompt> {
        let index = self.editable_message()?;
        let Some(Entry::User {
            text,
            attachments,
            skills,
            ..
        }) = self.transcript.entries.get(index)
        else {
            return None;
        };
        let prompt = Prompt {
            text: text.to_string(),
            attachments: attachments.clone(),
            skills: skills.clone(),
        };
        self.transcript.truncate(index);
        self.rewound = None;
        self.metadata.dropped_prompt = self.editable_prompt.take();
        if self.last_user_index().is_none() && self.metadata.title == title_from(&prompt.text) {
            self.metadata.title.clear();
        }
        self.save_metadata(cx);
        self.save_entries_soon(cx);
        cx.notify();
        Some(prompt)
    }

    pub(super) fn last_user_index(&self) -> Option<usize> {
        self.transcript
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::User { .. }))
    }

    pub fn retry_undelivered(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.deleted || !self.provider_registered(cx) {
            return;
        }
        let Some(Entry::User {
            text,
            attachments,
            skills,
            undelivered: true,
            ..
        }) = self.transcript.entries.get(index)
        else {
            return;
        };
        let prompt = Prompt {
            text: text.to_string(),
            attachments: attachments.clone(),
            skills: skills.clone(),
        };
        let notices = self
            .transcript
            .entries
            .get(index + 1..)
            .unwrap_or_default()
            .iter()
            .take_while(|entry| matches!(entry, Entry::Notice { is_error: true, .. }))
            .count();
        self.transcript.remove(index..=index + notices);
        self.send_message(prompt, cx);
    }

    pub(super) fn deliver(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        let stopping = self.run.as_ref().is_some_and(ActiveRun::stopping);
        let is_command = |prompt: &Prompt| agent_harness::leading_command(&prompt.text).is_some();
        let steering_command = self.run.is_some() && !stopping && !self.can_steer(&prompt);
        // Merging would turn the other message into the command's arguments.
        let merging_command = stopping
            && self
                .prompt_after_stop
                .as_ref()
                .is_some_and(|pending| is_command(pending) || is_command(&prompt));
        if self.working && (steering_command || merging_command) {
            self.next_queue_id += 1;
            self.queue.insert(
                0,
                QueuedMessage {
                    id: self.next_queue_id,
                    prompt,
                },
            );
            self.save_entries(cx);
            cx.notify();
            return;
        }
        self.user_stopped = false;
        self.editable_prompt = None;
        self.rewound = None;
        let new_turn = !self.working;
        if self.metadata.title.is_empty() {
            self.metadata.title = title_from(&prompt.text);
        }
        self.transcript.push_user(
            prompt.text.clone(),
            prompt.attachments.clone(),
            prompt.skills.clone(),
        );
        if !self.working {
            self.working_since = Some(Instant::now());
        }
        if !self.project_is_trusted(cx) {
            self.apply_phase_event(super::phase::PhaseEvent::Restrict, cx);
            self.user_stopped = true;
            self.fail_run("Agents are paused in Restricted mode".to_string(), cx);
            return;
        }
        self.apply_phase_event(super::phase::PhaseEvent::Trust, cx);
        self.apply_phase_event(super::phase::PhaseEvent::Send, cx);
        self.working = true;
        self.run_failed = false;
        self.metadata.outcome = None;
        self.touch(cx);

        if self.run.as_ref().is_some_and(ActiveRun::stopping) {
            match &mut self.prompt_after_stop {
                Some(pending) => pending.merge(prompt),
                None => {
                    self.prompt_after_stop = Some(prompt);
                    self.parked_prompt_entry = self.last_user_index();
                }
            }
            cx.notify();
            return;
        }
        self.hand_to_agent(prompt, new_turn, cx);
    }

    fn hand_to_agent(&mut self, prompt: Prompt, new_turn: bool, cx: &mut Context<Self>) {
        if !self.project_is_trusted(cx) {
            self.user_stopped = true;
            self.fail_run("Agents are paused in Restricted mode".to_string(), cx);
            self.apply_phase_event(super::phase::PhaseEvent::Restrict, cx);
            return;
        }
        if new_turn && (self.restart_on_next_send || self.metadata.dropped_prompt.is_some()) {
            self.finish_tracked_turn(agent_changes::TurnEnd::Interrupted, cx);
            self.run = None;
            self.restart_on_next_send = false;
        }
        if let Some(run) = &mut self.run {
            if let Some(starting) = &mut run.starting_turn {
                starting.prompts.push(prompt);
                cx.notify();
                return;
            }
            if new_turn && let Some(tracker) = agent_changes::agent_changes(cx) {
                self.start_followup_turn(tracker, prompt, cx);
                return;
            }
        }
        self.steer_or_start_run(prompt, new_turn, cx);
    }

    /// The agent stays running between turns, so a follow-up message begins a turn of its own.
    fn start_followup_turn(
        &mut self,
        tracker: gpui::Entity<agent_changes::AgentChangeTracker>,
        prompt: Prompt,
        cx: &mut Context<Self>,
    ) {
        self.finish_tracked_turn(agent_changes::TurnEnd::Interrupted, cx);
        let turn_prompt = self.turn_prompt();
        self.followups_started += 1;
        let number = self.followups_started;
        let Some(run) = &mut self.run else {
            return;
        };
        run.starting_turn = Some(StartingTurn {
            number,
            prompts: vec![prompt],
        });
        let key = self.change_session_key();
        let begin = tracker.update(cx, |tracker, cx| {
            tracker.begin_turn(key.clone(), &[self.metadata.cwd.clone().into()], cx)
        });
        cx.spawn(async move |this, cx| {
            let begun = begin.await;
            let turn = begun.as_ref().ok().copied();
            let used = this
                .update(cx, |session, cx| {
                    let Some(starting) = session.run.as_mut().and_then(|run| {
                        run.starting_turn
                            .take_if(|starting| starting.number == number)
                    }) else {
                        return false;
                    };
                    let turn = match begun {
                        Ok(turn) => turn,
                        Err(error) => {
                            session.fail_run(snapshot_failed(&error), cx);
                            return false;
                        }
                    };
                    if let Some(prompt) = turn_prompt {
                        tracker
                            .update(cx, |tracker, cx| tracker.describe_turn(turn, prompt, cx))
                            .detach_and_log_err(cx);
                    }
                    session.tracked_turn = Some((tracker.clone(), turn, key));
                    for (index, prompt) in starting.prompts.into_iter().enumerate() {
                        session.steer_or_start_run(prompt, index == 0, cx);
                    }
                    true
                })
                .unwrap_or(false);
            if let Some(turn) = turn.filter(|_| !used) {
                tracker.update(cx, |tracker, cx| {
                    tracker.end_turn(turn, agent_changes::TurnEnd::Interrupted, cx)
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn steer_or_start_run(&mut self, prompt: Prompt, new_turn: bool, cx: &mut Context<Self>) {
        if let Some(run) = &self.run {
            let mut text = prompt.text.clone();
            self.reject_reasons.attach(&mut text, Vec::new());
            let steer = SteerMessage {
                prompt: text,
                message_id: None,
                attachments: attachment_paths(&prompt.attachments),
                skills: prompt.skills.clone(),
                settings: self
                    .unsent_settings
                    .then(|| turn_settings(&self.metadata.settings)),
            };
            if run.steering.try_send(Steer::Message(steer)).is_ok() {
                self.unsent_settings = false;
                if new_turn {
                    self.turn_prompts = 1;
                    self.turn_prompt_id = None;
                } else {
                    self.turn_prompts += 1;
                }
                cx.notify();
                return;
            }
            self.reject_reasons.not_delivered();
            self.finish_tracked_turn(agent_changes::TurnEnd::Interrupted, cx);
            self.run = None;
        }
        self.start_run(prompt, cx);
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.prompt_after_stop = None;
        self.parked_prompt_entry = None;
        self.user_stopped = true;
        if self.run.is_some() {
            self.interrupt_run(cx);
        } else {
            self.working = false;
            self.apply_phase_event(super::phase::PhaseEvent::Done, cx);
            cx.notify();
        }
    }

    /// A second stop, or a stop with steered messages or background work in play, ends the whole run.
    fn interrupt_run(&mut self, cx: &mut Context<Self>) {
        let subagent_working = self.subagents.iter().any(|(id, subagent)| {
            subagent.status.is_none()
                && self
                    .tool_entry(id)
                    .is_some_and(|spawn| spawn.status == ToolStatus::Running)
        });
        let in_place = self.working
            && self.agent_loop.capabilities().stops_turn_in_place
            && !self.compacting
            && self.turn_prompts <= 1
            && self.background_tasks.is_empty()
            && self.known_tasks.is_empty()
            && !subagent_working;
        let Some(run) = &mut self.run else {
            return;
        };
        if run.starting_turn.take().is_some() {
            self.working = false;
            self.transcript.mark_last_message_undelivered();
            self.apply_phase_event(super::phase::PhaseEvent::Done, cx);
            self.save_entries_soon(cx);
            cx.notify();
            return;
        }
        let (acknowledge, acknowledged) = tokio::sync::oneshot::channel();
        if in_place
            && !run.stopping()
            && run.steering.try_send(Steer::StopTurn(acknowledge)).is_ok()
        {
            run.stopping_turn = true;
            run.stop_acknowledged = Some(acknowledged);
            let interrupt = run.interrupt.clone();
            run.stop_timeout = Some(cx.spawn(async move |_, cx| {
                cx.background_executor().timer(STOP_IN_PLACE_TIMEOUT).await;
                interrupt.cancel();
            }));
        } else {
            run.interrupt.cancel();
        }
    }

    pub(super) fn turn_stopped_in_place(&mut self, status: DoneStatus, cx: &mut Context<Self>) {
        self.apply_phase_event(super::phase::PhaseEvent::Done, cx);
        self.cancel_approvals(cx);
        self.pending_questions.clear();
        match self.prompt_after_stop.take() {
            Some(prompt) if !self.deleted => {
                self.working = true;
                self.working_since = Some(Instant::now());
                self.hand_to_agent(prompt, true, cx);
            }
            _ => {
                self.working = false;
                if status != DoneStatus::Interrupted || !self.user_stopped {
                    self.send_next_queued(cx);
                }
            }
        }
    }

    pub fn answer(&mut self, id: &str, answers: Vec<UserInputAnswer>, cx: &mut Context<Self>) {
        let Some(index) = self
            .pending_questions
            .iter()
            .position(|pending| pending.id() == id)
        else {
            return;
        };
        let mut pending = self.pending_questions.remove(index);
        if self.pending_questions.is_empty() && self.approvals.is_empty() {
            self.apply_phase_event(super::phase::PhaseEvent::InputResolved, cx);
        }
        cx.dismiss_system_notification(&self.metadata.id);
        if let Some(responder) = pending.responder.take()
            && responder.send(answers).is_err()
        {
            log::debug!("agent stopped waiting for an answer");
        }
        cx.notify();
    }

    pub(crate) fn drop_withdrawn_questions(&mut self, cx: &mut Context<Self>) {
        let before = self.pending_questions.len();
        self.pending_questions.retain(|pending| {
            !pending
                .responder
                .as_ref()
                .is_some_and(tokio::sync::oneshot::Sender::is_closed)
        });
        if self.pending_questions.len() == before {
            return;
        }
        if self.pending_questions.is_empty() && self.approvals.is_empty() {
            self.apply_phase_event(super::phase::PhaseEvent::InputResolved, cx);
            cx.dismiss_system_notification(&self.metadata.id);
        }
        cx.notify();
    }

    fn apply_permission_now(&mut self, permission: PermissionMode, cx: &mut Context<Self>) {
        if let Some(run) = &self.run {
            run.permission.send_replace(permission);
        }
        if !self.skips_prompts()
            && self.working
            && !self.capabilities.applies_permission_limits_mid_turn
        {
            let notice = ui_text::format(
                SharedString::new_static(KEEPS_LIMITS_NOTICE),
                &[("agent", &self.display_name)],
            );
            self.push_notice(notice.to_string(), false, cx);
        }
    }

    pub(super) fn skips_prompts(&self) -> bool {
        self.metadata.settings.permission.skips_prompts()
    }

    pub(crate) fn bind_native_project(&mut self, project: &gpui::Entity<project::Project>) {
        self.project = Some(project.downgrade());
        if let Some(sandbox) = self.agent_loop.default_sandbox(&self.metadata.cwd) {
            self.native_project = Some(project.downgrade());
            if self.native_sandbox.is_none() {
                self.set_native_sandbox(sandbox);
            }
        }
    }

    pub fn set_native_sandbox(&mut self, provider: Arc<dyn agent_spi::SandboxProvider>) {
        if let Some(selection) = &self.native_sandbox {
            selection.replace(provider);
        } else {
            self.native_sandbox = Some(Arc::new(agent_spi::SandboxSelection::new(provider)));
        }
    }

    fn project_is_trusted(&self, cx: &mut App) -> bool {
        self.project
            .as_ref()
            .and_then(|project| project.upgrade())
            .is_some_and(|project| {
                let worktrees = project.read(cx).worktree_store();
                let roots: Vec<_> = worktrees
                    .read(cx)
                    .visible_worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path())
                    .collect();
                (roots.is_empty() || roots.iter().any(|root| self.metadata.cwd.starts_with(root)))
                    && project::trusted_worktrees::TrustedWorktrees::agents_allowed(&worktrees, cx)
            })
    }

    pub(super) fn finish_tracked_turn(
        &mut self,
        end: agent_changes::TurnEnd,
        cx: &mut Context<Self>,
    ) {
        if let Some((tracker, turn, _)) = self.tracked_turn.take() {
            tracker.update(cx, |tracker, cx| tracker.end_turn(turn, end, cx));
        }
    }

    pub(super) fn start_run(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        self.reject_reasons.delivered();
        if !self.project_is_trusted(cx) {
            self.user_stopped = true;
            self.fail_run("Agents are paused in Restricted mode".to_string(), cx);
            return;
        }
        self.restart_on_next_send = false;
        self.unsent_settings = false;
        self.step_budget_reached = false;
        self.rewound = None;
        let turn_prompt = self.turn_prompt();
        self.runs_started += 1;
        let run_number = self.runs_started;
        self.turn_prompts = 1;
        self.turn_prompt_id = None;
        let drop_prompt = self.metadata.dropped_prompt.take();
        if drop_prompt.is_some() {
            self.save_metadata(cx);
        }
        let profile_id = self.metadata.kind.clone();
        let agent_loop = self.agent_loop.clone();
        let mut environment = SessionEnvironment::from_app(cx);
        let native_project = self
            .native_project
            .as_ref()
            .and_then(gpui::WeakEntity::upgrade);
        let ide_tools = native_project.as_ref().and_then(|project| {
            let tools = moon_kernel::PluginRegistry::try_global(cx)?
                .try_shared(&workspace_spi::PROJECT_AGENT_TOOLS)?;
            Some(tools.bind(project, cx))
        });
        if let Some(tools) = &ide_tools {
            environment.tools.extend_from_slice(tools.tools());
        }
        let turn_pieces = native_project.as_ref().map(|project| {
            agent_pieces::TurnPieces::for_turn(
                project,
                &self.metadata.cwd,
                self.metadata.settings.model.as_deref(),
                cx,
            )
        });
        environment.sandbox_selection = self.native_sandbox.clone();
        if self.metadata.native_session_id.is_none() {
            self.metadata.context = None;
        }
        let fork = self
            .metadata
            .native_session_id
            .is_none()
            .then(|| self.metadata.fork_source.clone())
            .flatten();
        self.native_fork_prompt = fork.is_some().then(|| prompt.clone());
        self.native_fork_errors.clear();
        let text = match self.metadata.fork_context.take() {
            context if fork.is_some() => {
                self.metadata.fork_context = context;
                prompt.text.clone()
            }
            Some(context) if agent_harness::leading_command(&prompt.text).is_none() => {
                self.save_metadata(cx);
                format!(
                    "Continue this conversation using the following prior conversation as context.\n<conversation>\n{context}\n</conversation>\n\n{}",
                    prompt.text
                )
            }
            context => {
                self.metadata.fork_context = context;
                prompt.text.clone()
            }
        };
        let settings = self.metadata.settings.clone();
        let mut request = RunRequest {
            prompt: text,
            attachments: attachment_paths(&prompt.attachments),
            skills: prompt.skills.clone(),
            model: settings.model,
            reasoning: settings.reasoning,
            model_options: settings.options,
            cwd: self.metadata.cwd.to_string_lossy().into_owned(),
            permission: settings.permission,
            resume: self.metadata.native_session_id.clone(),
            fork,
            auto_compact_tokens: self.auto_compact_tokens(cx),
            agent_options: AgentChatSettings::get_global(cx).agent_options(&self.metadata.kind),
            drop_prompt,
            ephemeral: false,
            profile: None,
        };
        let (steering_tx, steering_rx) = tokio::sync::mpsc::channel(32);
        let interrupt = CancellationToken::new();
        let (permission_tx, permission_rx) = tokio::sync::watch::channel(settings.permission);
        let (question_tx, question_rx) = futures::channel::mpsc::unbounded::<(
            Vec<UserInputQuestion>,
            tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
        )>();
        let controls = RunControls {
            request_input: Box::new(move |questions| {
                let (answer_tx, answer_rx) = tokio::sync::oneshot::channel();
                if question_tx.unbounded_send((questions, answer_tx)).is_err() {
                    log::debug!("agent asked a question after its chat closed");
                }
                answer_rx
            }),
            steering: steering_rx,
            interrupt: interrupt.clone(),
            permission: permission_rx,
            mode: agent_spi::fixed_agent_mode(self.agent_mode),
            permission_gate: Some(
                agent_spi::permission_gate(cx).unwrap_or_else(|| self.approval_gate(cx)),
            ),
            session_id: self.metadata.id.clone().into(),
            trusted: self.project_is_trusted(cx),
        };

        self.finish_tracked_turn(agent_changes::TurnEnd::Interrupted, cx);
        let interrupt_for_start = interrupt.clone();
        let baseline = agent_changes::agent_changes(cx).map(|tracker| {
            let key = self.change_session_key();
            let task = tracker.update(cx, |tracker, cx| {
                tracker.begin_turn(key.clone(), &[self.metadata.cwd.clone().into()], cx)
            });
            (tracker, key, task)
        });
        let saved_reasons = saved_reject_reasons(&self.metadata.cwd, cx);
        let events = cx.spawn(async move |this, cx| {
            let _ide_tools = ide_tools;
            if let Some((tracker, key, task)) = baseline {
                let turn = match task.await {
                    Ok(turn) => turn,
                    Err(error) => {
                        this.update(cx, |session, cx| {
                            session.fail_run(snapshot_failed(&error), cx)
                        })
                        .log_err();
                        return;
                    }
                };
                let started = this.update(cx, |session, cx| {
                    if let Some(prompt) = turn_prompt {
                        tracker
                            .update(cx, |tracker, cx| tracker.describe_turn(turn, prompt, cx))
                            .detach_and_log_err(cx);
                    }
                    session.tracked_turn = Some((tracker, turn, key));
                    if !session.project_is_trusted(cx) || interrupt_for_start.is_cancelled() {
                        session.fail_run(
                            "Session stopped before launch. Check folder trust and retry.".into(),
                            cx,
                        );
                        return false;
                    }
                    true
                });
                if !matches!(started, Ok(true)) {
                    return;
                }
            }
            let saved_reasons = match saved_reasons {
                Some(saved_reasons) => saved_reasons.await.log_err().unwrap_or_default(),
                None => Vec::new(),
            };
            let turn_pieces = match turn_pieces {
                Some(turn_pieces) => turn_pieces.await,
                None => Default::default(),
            };
            environment.pieces.clone_from(&turn_pieces.pieces);
            environment.tools.extend_from_slice(&turn_pieces.tools);
            cx.update(|cx| add_extension_tools(&mut environment, cx));
            let environment = Arc::new(environment);
            let Ok(run) = this.update(cx, |session, cx| {
                session
                    .reject_reasons
                    .attach(&mut request.prompt, saved_reasons);
                spawn_agent_work(cx, async move {
                    agent_loop
                        .execute_run(profile_id, request, environment, controls)
                        .await
                })
            }) else {
                return;
            };
            let stream = match run.await {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => {
                    this.update(cx, |this, cx| this.fail_run_with_error(error, cx))
                        .log_err();
                    return;
                }
                Err(error) => {
                    this.update(cx, |this, cx| this.fail_run(error.to_string(), cx))
                        .log_err();
                    return;
                }
            };
            let events = stream
                .map(RunInput::Event)
                .chain(futures::stream::iter([RunInput::Ended]));
            let questions = question_rx.map(|(questions, responder)| RunInput::Question {
                questions,
                responder,
            });
            let mut inputs =
                futures::stream::select(events, questions).ready_chunks(RUN_INPUT_BATCH);
            while let Some(batch) = inputs.next().await {
                let Ok(stream) = this.update(cx, |this, cx| this.apply_run_inputs(batch, cx))
                else {
                    return;
                };
                if stream.is_break() {
                    break;
                }
            }
            this.update(cx, |this, cx| {
                // A queued message can already have started the next run from this one's last events.
                if this.runs_started == run_number {
                    this.run_ended(cx);
                }
            })
            .log_err();
        });
        self.run = Some(ActiveRun {
            steering: steering_tx,
            interrupt,
            stopping_turn: false,
            stop_acknowledged: None,
            stop_timeout: None,
            permission: permission_tx,
            starting_turn: None,
            _events: events,
        });
        cx.notify();
    }

    pub(crate) fn apply_run_inputs(
        &mut self,
        inputs: Vec<RunInput>,
        cx: &mut Context<Self>,
    ) -> ControlFlow<()> {
        for input in inputs {
            match input {
                RunInput::Event(Ok(event)) => self.apply_event(event, cx),
                RunInput::Event(Err(error)) => {
                    if let Some(event) = super::phase::error_event(&error) {
                        self.apply_phase_event(event, cx);
                    }
                    self.push_notice(error.to_string(), true, cx);
                }
                RunInput::Question {
                    questions,
                    responder,
                } => {
                    let (relay_tx, relay_rx) = tokio::sync::oneshot::channel();
                    cx.spawn(async move |this, cx| {
                        if agent_stopped_waiting(responder, relay_rx).await {
                            this.update(cx, |this, cx| this.drop_withdrawn_questions(cx))
                                .log_err();
                        }
                    })
                    .detach();
                    self.push_question(questions, relay_tx, cx);
                }
                RunInput::Ended => return ControlFlow::Break(()),
            }
        }
        ControlFlow::Continue(())
    }

    pub(crate) fn fail_run_with_error(&mut self, error: HarnessError, cx: &mut Context<Self>) {
        if self.native_fork_pending() {
            log::warn!("native fork failed, sending the conversation as context instead: {error}");
            self.native_fork_failed = true;
            self.run_ended(cx);
            return;
        }
        self.run_failed = true;
        let transitioned = super::phase::error_event(&error)
            .is_some_and(|event| self.apply_phase_event(event, cx));
        if !transitioned {
            self.apply_phase_event(super::phase::PhaseEvent::Done, cx);
        }
        if let agent_spi::SessionPhase::Crashed { exit_code, .. } = self.phase {
            self.finish_tracked_turn(agent_changes::TurnEnd::Crashed { exit_code }, cx);
        } else {
            self.transcript.mark_last_message_undelivered();
        }
        self.reject_reasons.not_delivered();
        self.push_notice(error.to_string(), true, cx);
        self.run_ended(cx);
    }

    pub(crate) fn fail_run(&mut self, message: String, cx: &mut Context<Self>) {
        if self.native_fork_pending() {
            log::warn!(
                "native fork failed, sending the conversation as context instead: {message}"
            );
            self.native_fork_failed = true;
            self.run_ended(cx);
            return;
        }
        self.run_failed = true;
        self.apply_phase_event(super::phase::PhaseEvent::Done, cx);
        self.transcript.mark_last_message_undelivered();
        self.reject_reasons.not_delivered();
        self.push_notice(message, true, cx);
        self.run_ended(cx);
    }

    pub(super) fn native_fork_pending(&self) -> bool {
        self.native_fork_prompt.is_some() && self.metadata.native_session_id.is_none()
    }

    pub(crate) fn run_ended(&mut self, cx: &mut Context<Self>) {
        if self.user_stopped {
            self.apply_phase_event(super::phase::PhaseEvent::Done, cx);
        }
        self.finish_tracked_turn(agent_changes::TurnEnd::Interrupted, cx);
        // The agent ended before it got these messages, so the next run takes them.
        if let Some(starting) = self.run.take().and_then(|run| run.starting_turn) {
            for prompt in starting.prompts {
                match &mut self.prompt_after_stop {
                    Some(pending) => pending.merge(prompt),
                    None => self.prompt_after_stop = Some(prompt),
                }
            }
        }
        self.background_tasks.clear();
        self.known_tasks.clear();
        self.cancel_approvals(cx);
        self.pending_questions.clear();
        self.cancel_running_tools();
        for subagent in self.subagents.values_mut() {
            subagent.transcript.cancel_running_tools();
            subagent.status.get_or_insert(DoneStatus::Interrupted);
        }
        self.save_entries_soon(cx);
        if std::mem::take(&mut self.native_fork_failed)
            && let Some(prompt) = self.native_fork_prompt.take()
            && !self.deleted
        {
            self.native_fork_errors.clear();
            self.metadata.fork_source = None;
            self.save_metadata(cx);
            self.working = true;
            self.start_run(prompt, cx);
            cx.notify();
            return;
        }
        match self.prompt_after_stop.take() {
            Some(prompt) if !self.deleted => {
                self.working = true;
                self.working_since = Some(Instant::now());
                self.start_run(prompt, cx);
            }
            _ => {
                self.working = false;
                if !self.user_stopped {
                    self.send_next_queued(cx);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn send_next_queued(&mut self, cx: &mut Context<Self>) {
        if self.working
            || self.deleted
            || self.phase != agent_spi::SessionPhase::Ready
            || !self.provider_registered(cx)
        {
            return;
        }
        if let Some(next) = self.take_next_queued() {
            self.deliver(next.prompt, cx);
        }
    }

    pub(super) fn close_for_deletion(&mut self, cx: &mut Context<Self>) -> Vec<Task<()>> {
        self.deleted = true;
        self.rate_limit_timer = None;
        self.finish_tracked_turn(agent_changes::TurnEnd::Interrupted, cx);
        self.run = None;
        self.pending_entries_save = None;
        self.prompt_after_stop = None;
        self.cancel_approvals(cx);
        self.pending_questions.clear();
        self.working = false;
        cx.notify();
        vec![std::mem::replace(&mut self.save_task, Task::ready(()))]
    }
}

fn snapshot_failed(error: &anyhow::Error) -> String {
    format!("Could not save the pre-edit snapshot. Check disk space and retry. {error}")
}
