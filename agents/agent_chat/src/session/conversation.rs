use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use agent_changes::{
    CheckRun, NoteId, NoteKind, OverlayNote, RejectReason, SessionConversations,
    SessionConversationsBackend, SessionKey, TurnAccount, TurnPrompt, TurnSummary,
};
use agent_harness::{ToolCall, view::single_line};
use agent_pieces::{CargoCommand, cargo_failed};
use agent_spi::{AgentLoop, ContextSnapshot, ToolDispatch, ToolStatus};
use anyhow::{Context as _, Result, bail};
use gpui::{App, AppContext as _, Context, Entity, SharedString, Task};
use ui_text::text;

use super::{
    AgentSession, AgentStore, agent_title, fork_context,
    transcript::{Entry, ToolEntry},
};

const MAX_REASONS_PER_PROMPT: usize = 10;

/// What a conversation rewind dropped, so that it can come back.
pub(super) struct RewoundConversation {
    entries: Vec<Entry>,
    pub(super) agent_loop: Arc<dyn AgentLoop>,
    fork_context: Option<String>,
    context: Option<ContextSnapshot>,
    native_session_id: Option<String>,
    editable_prompt: Option<String>,
    step_budget_reached: bool,
}

/// Reasons for rejected changes on their way to the agent.
#[derive(Default)]
pub(super) struct RejectReasons {
    unsent: Vec<RejectReason>,
    /// What the last prompt carried, kept until it is known that the agent got it.
    last_sent: Vec<RejectReason>,
    told: collections::HashSet<NoteId>,
}

impl RejectReasons {
    /// The agent got everything it was sent so far.
    pub(super) fn delivered(&mut self) {
        self.last_sent.clear();
    }

    /// Adds the waiting reasons to `prompt`, and those in `notes` that this agent was not told.
    pub(super) fn attach(&mut self, prompt: &mut String, notes: Vec<OverlayNote>) {
        self.delivered();
        // The words after a slash command are its arguments.
        if agent_harness::leading_command(prompt).is_some() {
            return;
        }
        let mut reasons = std::mem::take(&mut self.unsent);
        for note in notes {
            if reasons.len() >= MAX_REASONS_PER_PROMPT {
                break;
            }
            if note.kind != NoteKind::RejectReason
                || note.stale
                || self.told.contains(&note.id)
                || reasons.iter().any(|reason| reason.note == note.id)
            {
                continue;
            }
            reasons.push(RejectReason {
                note: note.id,
                path: note.abs_path.to_string_lossy().into_owned(),
                symbol: note.symbol_path,
                reason: note.body,
            });
        }
        if reasons.is_empty() {
            return;
        }
        prompt.push_str(
            "\n\n<rejected_changes>\nThe person rejected these agent changes in review and said why. Take the reasons into account when you edit this code again.\n",
        );
        for reason in &reasons {
            let place = if reason.symbol == reason.path {
                reason.path.clone()
            } else {
                format!("{} in {}", reason.symbol, reason.path)
            };
            prompt.push_str(&format!("- {place}: {}\n", single_line(&reason.reason)));
        }
        prompt.push_str("</rejected_changes>");
        self.told.extend(reasons.iter().map(|reason| reason.note));
        self.last_sent = reasons;
    }

    /// The last prompt never reached the agent, so the next one carries its reasons again.
    pub(super) fn not_delivered(&mut self) {
        for reason in &self.last_sent {
            self.told.remove(&reason.note);
        }
        self.unsent.splice(..0, self.last_sent.drain(..));
    }

    #[cfg(test)]
    pub(super) fn push_for_test(&mut self, reason: RejectReason) {
        self.unsent.push(reason);
    }

    fn withdraw(&mut self, note: NoteId) {
        self.unsent.retain(|reason| reason.note != note);
        self.last_sent.retain(|reason| reason.note != note);
    }
}

fn entry_of_turn(entries: &[Entry], prompt: &TurnPrompt) -> Option<usize> {
    let recorded = prompt.transcript_entry as usize;
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            matches!(entry, Entry::User { text, at, .. }
                if *at == prompt.sent_at && agent_title(text) == prompt.title)
        })
        .map(|(index, _)| index)
        // Entries before it may have been removed since, which moves it up.
        .min_by_key(|index| index.abs_diff(recorded))
}

fn check_run(tool: &ToolEntry) -> Option<CheckRun> {
    let ToolCall::Exec { command } = &tool.call else {
        return None;
    };
    let command = CargoCommand::find(command).filter(|command| command.is_check())?;
    let failed = match tool.status {
        ToolStatus::Completed => false,
        ToolStatus::Failed => true,
        ToolStatus::Running | ToolStatus::Canceled => return None,
    };
    let output = tool.output.as_deref().unwrap_or_default();
    let passed = !cargo_failed(output, failed);
    Some(CheckRun {
        command: SharedString::new_static(match command {
            CargoCommand::Check => "cargo check",
            CargoCommand::Clippy => "cargo clippy",
            CargoCommand::Test => "cargo test",
            CargoCommand::Build => "cargo build",
        }),
        passed,
        error_code: (!passed)
            .then(|| {
                output.lines().find_map(|line| {
                    let (_, rest) = line.split_once("error[")?;
                    let (code, _) = rest.split_once(']')?;
                    Some(SharedString::from(code.to_owned()))
                })
            })
            .flatten(),
    })
}

impl AgentSession {
    /// The message that starts the next turn, for the turn's row in the review.
    pub(super) fn turn_prompt(&mut self) -> Option<TurnPrompt> {
        let index = self
            .parked_prompt_entry
            .take()
            .or_else(|| self.last_user_index())?;
        let Entry::User { text, at, .. } = self.transcript.entries.get(index)? else {
            return None;
        };
        Some(TurnPrompt {
            title: agent_title(text),
            transcript_entry: u32::try_from(index).ok()?,
            sent_at: *at,
        })
    }

    fn turn_account(
        &self,
        turn: &TurnSummary,
        later: &[TurnSummary],
        cx: &App,
    ) -> Option<TurnAccount> {
        let entries = &self.transcript.entries;
        let start = entry_of_turn(entries, turn.prompt.as_ref()?)?;
        let end = later
            .iter()
            .filter_map(|turn| entry_of_turn(entries, turn.prompt.as_ref()?))
            .filter(|index| *index > start)
            .min()
            .unwrap_or(entries.len());
        let entries = entries.get(start..end)?;
        let why = entries.iter().rev().find_map(|entry| match entry {
            Entry::Assistant { markdown, .. } => markdown
                .read(cx)
                .source()
                .split("\n\n")
                .map(single_line)
                .find(|paragraph| !paragraph.is_empty())
                .map(SharedString::from),
            _ => None,
        });
        let checks = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Tool(tool) => check_run(tool),
                _ => None,
            })
            .collect();
        Some(TurnAccount { why, checks })
    }

    fn rewind_unavailable(&self, turn: &TurnSummary) -> Option<SharedString> {
        if self.agent_loop.capabilities().tool_dispatch != ToolDispatch::Host {
            return Some(text!(
                "{agent} keeps its own conversation, so Moon can't make it forget turns.",
                agent = self.display_name
            ));
        }
        if self.working {
            return Some(text!("The agent is still working. Stop it first."));
        }
        let Some(prompt) = &turn.prompt else {
            return Some(text!(
                "This turn is from before Moon recorded where turns start in a chat."
            ));
        };
        entry_of_turn(&self.transcript.entries, prompt)
            .is_none()
            .then(|| text!("The agent already forgot this turn."))
    }

    fn rewind_conversation(&mut self, turn: &TurnSummary, cx: &mut Context<Self>) -> Result<()> {
        if let Some(reason) = self.rewind_unavailable(turn) {
            bail!("{reason}");
        }
        let index = turn
            .prompt
            .as_ref()
            .and_then(|prompt| entry_of_turn(&self.transcript.entries, prompt))
            .context("the turn is not in the chat any more")?;
        let registry = agent_spi::agent_registry(cx);
        let harness = registry
            .instantiate_harness(&self.metadata.kind)
            .context("the agent is not available any more")?;
        // A loop that Moon runs holds the conversation itself, so forgetting needs a new one.
        let agent_loop = registry.instantiate_loop(&self.metadata.kind, harness);
        self.finish_tracked_turn(agent_changes::TurnEnd::Interrupted, cx);
        self.run = None;
        let entries = self.transcript.split_off(index);
        self.rewound = Some(RewoundConversation {
            entries,
            agent_loop: std::mem::replace(&mut self.agent_loop, agent_loop),
            fork_context: self.metadata.fork_context.take(),
            context: self.metadata.context.take(),
            native_session_id: self.metadata.native_session_id.take(),
            editable_prompt: self.editable_prompt.take(),
            step_budget_reached: std::mem::take(&mut self.step_budget_reached),
        });
        self.metadata.fork_context = fork_context(&self.transcript.serialize(cx));
        self.touch(cx);
        cx.notify();
        Ok(())
    }

    fn undo_conversation_rewind(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let rewound = self
            .rewound
            .take()
            .context("the conversation went on since the rewind, so it can't be undone")?;
        self.transcript.extend(rewound.entries);
        self.agent_loop = rewound.agent_loop;
        self.metadata.fork_context = rewound.fork_context;
        self.metadata.context = rewound.context;
        self.metadata.native_session_id = rewound.native_session_id;
        self.editable_prompt = rewound.editable_prompt;
        self.step_budget_reached = rewound.step_budget_reached;
        self.touch(cx);
        cx.notify();
        Ok(())
    }
}

/// Finds the chats that the review asks about, opening them when needed.
pub(crate) struct ChatConversations {
    explicit_store: Option<Entity<AgentStore>>,
}

impl ChatConversations {
    fn existing_store(&self, cx: &App) -> Option<Entity<AgentStore>> {
        self.explicit_store
            .clone()
            .or_else(|| AgentStore::try_global(cx))
    }

    fn open(&self, session: &SessionKey, cx: &mut App) -> Task<Result<Entity<AgentSession>>> {
        let Some(store) = self.existing_store(cx) else {
            return Task::ready(Err(anyhow::anyhow!("no chat was opened yet")));
        };
        store.update(cx, |store, cx| store.open_session(&session.session_id, cx))
    }

    fn with_session<T: 'static>(
        &self,
        session: &SessionKey,
        update: impl FnOnce(&mut AgentSession, &mut Context<AgentSession>) -> Result<T> + 'static,
        cx: &mut App,
    ) -> Task<Result<T>> {
        let opening = self.open(session, cx);
        cx.spawn(async move |cx| {
            let session = opening.await?;
            session.update(cx, update)
        })
    }
}

impl SessionConversationsBackend for ChatConversations {
    fn find_session(&self, id: Option<&str>, roots: &[PathBuf], cx: &App) -> Option<SessionKey> {
        let store = self.existing_store(cx)?;
        let store = store.read(cx);
        let metadata = store
            .sessions_metadata()
            .filter(|metadata| match id {
                Some(id) => metadata.id == id,
                None => roots.iter().any(|root| metadata.cwd.starts_with(root)),
            })
            .max_by_key(|metadata| metadata.updated_at)?;
        Some(SessionKey {
            session_id: metadata.id.clone().into(),
            provider: metadata.kind.clone(),
            label: agent_spi::agent_registry(cx).display_name(&metadata.kind),
        })
    }

    fn turn_account(
        &self,
        session: &SessionKey,
        turn: &TurnSummary,
        later: &[TurnSummary],
        cx: &mut App,
    ) -> Task<Option<TurnAccount>> {
        let turn = turn.clone();
        let later = later.to_vec();
        let account = self.with_session(
            session,
            move |session, cx| Ok(session.turn_account(&turn, &later, cx)),
            cx,
        );
        cx.spawn(async move |_| match account.await {
            Ok(account) => account,
            Err(error) => {
                log::debug!("no conversation for the reviewed turn: {error:#}");
                None
            }
        })
    }

    fn rewind_unavailable(
        &self,
        session: &SessionKey,
        turn: &TurnSummary,
        cx: &mut App,
    ) -> Task<Option<SharedString>> {
        let turn = turn.clone();
        let reason = self.with_session(
            session,
            move |session, _| Ok(session.rewind_unavailable(&turn)),
            cx,
        );
        cx.spawn(async move |_| {
            reason.await.unwrap_or_else(|error| {
                Some(text!(
                    "Moon can't open this chat: {error}",
                    error = format!("{error:#}")
                ))
            })
        })
    }

    fn rewind(&self, session: &SessionKey, turn: &TurnSummary, cx: &mut App) -> Task<Result<()>> {
        let turn = turn.clone();
        self.with_session(
            session,
            move |session, cx| session.rewind_conversation(&turn, cx),
            cx,
        )
    }

    fn undo_rewind(&self, session: &SessionKey, cx: &mut App) -> Task<Result<()>> {
        self.with_session(session, AgentSession::undo_conversation_rewind, cx)
    }

    fn tell_reject_reason(
        &self,
        session: &SessionKey,
        reason: RejectReason,
        cx: &mut App,
    ) -> Task<Result<()>> {
        self.with_session(
            session,
            move |session, _| {
                session.reject_reasons.unsent.push(reason);
                Ok(())
            },
            cx,
        )
    }

    fn withdraw_reject_reason(&self, session: &SessionKey, note: NoteId, cx: &mut App) {
        let loaded = self
            .existing_store(cx)
            .and_then(|store| store.read(cx).loaded_session(&session.session_id));
        if let Some(session) = loaded {
            session.update(cx, |session, _| session.reject_reasons.withdraw(note));
        }
    }
}

pub(crate) fn create_session_conversations(cx: &mut App) -> Entity<SessionConversations> {
    cx.new(|_| {
        SessionConversations(Rc::new(ChatConversations {
            explicit_store: None,
        }))
    })
}

#[cfg(test)]
pub(crate) fn conversations_for_store(
    store: Entity<AgentStore>,
) -> Rc<dyn SessionConversationsBackend> {
    Rc::new(ChatConversations {
        explicit_store: Some(store),
    })
}

/// Reasons that people gave agents in `root` before, also in other chats.
pub(super) fn saved_reject_reasons(
    root: &Path,
    cx: &App,
) -> Option<Task<Result<Vec<OverlayNote>>>> {
    let tracker = agent_changes::agent_changes(cx)?;
    let tracker = tracker.read(cx);
    tracker
        .checkpoints_unavailable(cx)
        .is_none()
        .then(|| tracker.notes_for_project(root, cx))
}
