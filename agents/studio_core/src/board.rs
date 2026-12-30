//! The state in memory: a full copy of the rows that are still live in the database.

use std::collections::BTreeMap;

use crate::model::*;
use crate::outcome::OutcomeResult;

/// The engine keeps exactly one `Board`, on the foreground. The UI reads it instead of the
/// database, except for logs and old file contents. A `Done` thread has only its `Thread` row
/// here; its sessions are loaded when the thread is opened.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Board {
    pub projects: BTreeMap<ProjectId, Project>,
    pub threads: BTreeMap<ThreadId, Thread>,
    pub sessions: BTreeMap<SessionId, Session>,
    pub step_runs: BTreeMap<StepRunId, StepRun>,
    pub agent_runs: BTreeMap<AgentRunId, AgentRun>,
    pub cards: BTreeMap<CardId, Card>,
    pub requirements: BTreeMap<RequirementId, Requirement>,
    /// The latest 200 messages of each project; older ones are read from `Store` in pages.
    pub messages: BTreeMap<MessageId, Message>,
}

/// How many messages of each project stay in memory.
const MESSAGES_KEPT: usize = 200;

impl Board {
    /// Threads that wait for the person, oldest first. Title bar, sidebar and notices all use it.
    /// A card without a thread, such as `CARD-PROJECT`, counts on its own (`FR-BAR-02.AC1`).
    pub fn needs_you(&self, project: Option<ProjectId>) -> Vec<ThreadId> {
        let mut waiting: Vec<_> = self
            .threads_of(project)
            .filter(|thread| matches!(thread.state, ThreadState::NeedsYou | ThreadState::Ready))
            .map(|thread| {
                let since = self
                    .open_card(thread.id)
                    .map_or(thread.updated_at, |card| card.opened_at);
                (since, thread.id)
            })
            .collect();
        waiting.sort();
        waiting.into_iter().map(|(_, thread)| thread).collect()
    }

    /// The "Working" group of the sidebar: also threads that wait for their turn, are paused or
    /// are being merged. Oldest first.
    pub fn working(&self, project: Option<ProjectId>) -> Vec<ThreadId> {
        let mut working: Vec<_> = self
            .threads_of(project)
            .filter(|thread| {
                matches!(
                    thread.state,
                    ThreadState::Waiting
                        | ThreadState::Working
                        | ThreadState::Paused { .. }
                        | ThreadState::Merging
                )
            })
            .map(|thread| (thread.created_at, thread.id))
            .collect();
        working.sort();
        working.into_iter().map(|(_, thread)| thread).collect()
    }

    /// Runs whose CLI is alive, also those that wait for a permission (`SBR-11`).
    pub fn agents_running(&self) -> usize {
        self.agent_runs.values().filter(|run| run.is_live()).count()
    }

    /// The thread's own open card, or the card it shares with other threads that stopped for the
    /// same reason (`FR-CARD-11.AC2`).
    pub fn open_card(&self, thread: ThreadId) -> Option<&Card> {
        let mut open = self
            .cards
            .values()
            .filter(|card| card.state == CardState::Open);
        open.clone()
            .find(|card| card.thread == Some(thread))
            .or_else(|| open.find(|card| self.shares_card(card, thread)))
    }

    /// The one card that ⌘↵ may press (`SBR-22`, `FR-CARD-13`).
    pub fn primary_card(
        &self,
        focused: Option<CardId>,
        open_thread: Option<ThreadId>,
    ) -> Option<CardId> {
        let card = match focused {
            Some(card) => self.cards.get(&card)?,
            None => self.open_card(open_thread?)?,
        };
        (card.state == CardState::Open).then_some(card.id)
    }

    /// Changes to rows that are not kept in memory do nothing here.
    pub fn apply(&mut self, change: Change) {
        match change {
            Change::Project(row) => {
                self.projects.insert(row.id, row);
            }
            Change::Thread(row) => {
                self.threads.insert(row.id, row);
            }
            Change::Session(row) => {
                self.sessions.insert(row.id, row);
            }
            Change::StepRun(row) => {
                self.step_runs.insert(row.id, row);
            }
            Change::AgentRun(row) => {
                self.agent_runs.insert(row.id, row);
            }
            Change::Card(row) => {
                self.cards.insert(row.id, row);
            }
            Change::Requirement(row) => {
                self.requirements.insert(row.id, row);
            }
            Change::Message(row) => {
                let project = row.project;
                self.messages.insert(row.id, row);
                let kept: Vec<_> = self
                    .messages
                    .values()
                    .filter(|message| message.project == project)
                    .map(|message| message.id)
                    .collect();
                for old in kept.iter().rev().skip(MESSAGES_KEPT) {
                    self.messages.remove(old);
                }
            }
            Change::RemoveThread(thread) => self.remove_thread(thread),
            Change::ThreadWords(_)
            | Change::ArtifactVersion(_)
            | Change::Recording(_)
            | Change::ThreadVersion(_)
            | Change::MergeStarted(_)
            | Change::MergeFinished(_)
            | Change::CommandApproved { .. }
            | Change::Override { .. }
            | Change::SetupChange(_) => {}
        }
    }

    /// The same rows that `ON DELETE CASCADE` removes from the database.
    pub(crate) fn remove_thread(&mut self, thread: ThreadId) {
        self.threads.remove(&thread);
        self.sessions.retain(|_, session| session.thread != thread);
        self.step_runs
            .retain(|_, step| self.sessions.contains_key(&step.session));
        self.agent_runs
            .retain(|_, run| self.step_runs.contains_key(&run.step_run));
        self.cards.retain(|_, card| {
            card.thread != Some(thread)
                && card
                    .session
                    .is_none_or(|session| self.sessions.contains_key(&session))
        });
        self.requirements
            .retain(|_, requirement| requirement.thread != thread);
        for message in self.messages.values_mut() {
            if message.thread == Some(thread) {
                message.thread = None;
            }
        }
    }

    fn threads_of(&self, project: Option<ProjectId>) -> impl Iterator<Item = &Thread> {
        self.threads
            .values()
            .filter(move |thread| project.is_none_or(|project| thread.project == project))
    }

    /// The session that runs, or will run next. `OnHold` and `Done` sessions are not it.
    pub(crate) fn live_session(&self, thread: ThreadId) -> Option<&Session> {
        self.current_sessions(thread).find(|session| {
            matches!(
                session.state,
                SessionState::Waiting
                    | SessionState::Running
                    | SessionState::NeedsYou
                    | SessionState::Paused
            )
        })
    }

    /// The sessions of the thread's current version that were not dropped.
    pub(crate) fn current_sessions(&self, thread: ThreadId) -> impl Iterator<Item = &Session> {
        let version = self.threads.get(&thread).map(|thread| thread.version);
        self.sessions.values().filter(move |session| {
            session.thread == thread
                && Some(session.version) == version
                && session.state != SessionState::Dropped
        })
    }

    pub(crate) fn latest_step_run(&self, session: SessionId, step: usize) -> Option<&StepRun> {
        self.step_runs
            .values()
            .rfind(|run| run.session == session && run.step == step)
    }

    pub(crate) fn runs_of(&self, step_run: StepRunId) -> impl Iterator<Item = &AgentRun> {
        self.agent_runs
            .values()
            .filter(move |run| run.step_run == step_run)
    }

    /// The CLI that made this session stop: the one of its last run that did not finish.
    pub(crate) fn stopped_provider(&self, session: SessionId) -> Option<&str> {
        self.agent_runs
            .values()
            .rfind(|run| {
                run.state == AgentRunState::Lost
                    && self
                        .step_runs
                        .get(&run.step_run)
                        .is_some_and(|step| step.session == session)
            })
            .map(|run| run.provider.as_str())
    }

    /// A shared card has no thread; its session tells which CLI it is about.
    pub(crate) fn shares_card(&self, card: &Card, thread: ThreadId) -> bool {
        let Some(row) = self.threads.get(&thread) else {
            return false;
        };
        let (CardState::Open, None, Some(stopped), CardBody::Stopped { .. }) =
            (card.state, card.thread, card.session, &card.body)
        else {
            return false;
        };
        row.state == ThreadState::NeedsYou
            && row.project == card.project
            && !self
                .cards
                .values()
                .any(|card| card.state == CardState::Open && card.thread == Some(thread))
            && self.live_session(thread).is_some_and(|session| {
                self.stopped_provider(session.id).is_some()
                    && self.stopped_provider(session.id) == self.stopped_provider(stopped)
            })
    }
}

impl AgentRun {
    pub(crate) fn is_live(&self) -> bool {
        matches!(
            self.state,
            AgentRunState::Running | AgentRunState::WaitingForPermission
        )
    }

    /// The agent did its part, and Moon has not committed it yet. `ended_at` is set once Moon has
    /// nothing left to do for the run.
    pub(crate) fn is_uncommitted(&self) -> bool {
        self.is_done() && self.ended_at.is_none()
    }

    pub(crate) fn is_done(&self) -> bool {
        let result = self.outcome.as_ref().map(|outcome| &outcome.result);
        matches!(result, Some(OutcomeResult::Done { .. }))
    }

    /// The question that no card has shown yet (`SBR-07`). Its card sets `ended_at`.
    pub(crate) fn unasked_question(&self) -> Option<CardBody> {
        match &self.outcome.as_ref()?.result {
            OutcomeResult::Question { question, options } if self.ended_at.is_none() => {
                Some(CardBody::Question {
                    question: question.clone(),
                    options: options.clone(),
                })
            }
            _ => None,
        }
    }
}

/// A change to exactly one row. It overwrites the whole row: rows are small, and one transaction
/// holds them all.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Project(Project),
    Thread(Thread),
    ThreadWords(ThreadWords),
    Session(Session),
    StepRun(StepRun),
    AgentRun(AgentRun),
    Card(Card),
    ArtifactVersion(ArtifactVersion),
    Requirement(Requirement),
    Message(Message),
    Recording(Recording),
    ThreadVersion(ThreadVersion),
    /// `merge_journal` is written before git is touched and removed once the outcome is known
    /// (ADR-29).
    MergeStarted(MergeJournal),
    MergeFinished(ThreadId),
    CommandApproved {
        project: ProjectId,
        command: ProjectCommand,
        at: Millis,
    },
    /// An empty `value` goes back to the default.
    Override {
        field: String,
        value: Option<serde_json::Value>,
    },
    SetupChange(SetupChangeRow),
    /// Removes the thread and everything it owns, once Undo has expired.
    RemoveThread(ThreadId),
}
