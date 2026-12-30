//! The working copy that one event is worked out on.

use std::collections::BTreeMap;

use super::{Effect, Ignored, Limits, NewIds, Transition};
use crate::board::{Board, Change};
use crate::config::{MoonTask, StepAction, StepSetup};
use crate::model::*;

pub(super) type Handled = Result<(), Ignored>;

const GONE: Ignored = Ignored("the row is not on the board");

/// Changes are found by comparing with the board the event came in on, so a function here only has
/// to leave `board` right. An `Err` throws the whole draft away.
pub(super) struct Draft<'a> {
    before: &'a Board,
    pub board: Board,
    pub effects: Vec<Effect>,
    /// Rows that the board does not keep.
    pub other_changes: Vec<Change>,
    pub limits: Limits,
    pub now: Millis,
    ids: &'a mut dyn NewIds,
}

macro_rules! rows {
    ($($name:ident, $name_mut:ident, $table:ident, $id:ident, $row:ident;)*) => {$(
        pub fn $name(&self, id: $id) -> Result<&$row, Ignored> {
            self.board.$table.get(&id).ok_or(GONE)
        }
        pub fn $name_mut(&mut self, id: $id) -> Result<&mut $row, Ignored> {
            self.board.$table.get_mut(&id).ok_or(GONE)
        }
    )*};
}

impl<'a> Draft<'a> {
    pub fn new(board: &'a Board, limits: Limits, now: Millis, ids: &'a mut dyn NewIds) -> Self {
        Self {
            before: board,
            board: board.clone(),
            effects: Vec::new(),
            other_changes: Vec::new(),
            limits,
            now,
            ids,
        }
    }

    rows! {
        project, project_mut, projects, ProjectId, Project;
        thread, thread_mut, threads, ThreadId, Thread;
        session, session_mut, sessions, SessionId, Session;
        step_run, step_run_mut, step_runs, StepRunId, StepRun;
        agent_run, agent_run_mut, agent_runs, AgentRunId, AgentRun;
        card, card_mut, cards, CardId, Card;
    }

    pub fn new_id(&mut self) -> i64 {
        self.ids.next()
    }

    pub fn finish(self) -> Transition {
        let (before, after) = (self.before, self.board);
        let removed: Vec<_> = before
            .threads
            .keys()
            .filter(|thread| !after.threads.contains_key(thread))
            .map(|thread| Change::RemoveThread(*thread))
            .collect();
        // Parents come before children, and an old card is closed before a new one opens: the
        // database checks both within the transaction.
        let mut changes = Vec::new();
        changed(
            &before.projects,
            after.projects,
            Change::Project,
            &mut changes,
        );
        changed(&before.threads, after.threads, Change::Thread, &mut changes);
        changed(
            &before.messages,
            after.messages,
            Change::Message,
            &mut changes,
        );
        changes.extend(self.other_changes);
        changed(
            &before.sessions,
            after.sessions,
            Change::Session,
            &mut changes,
        );
        changed(
            &before.step_runs,
            after.step_runs,
            Change::StepRun,
            &mut changes,
        );
        changed(
            &before.agent_runs,
            after.agent_runs,
            Change::AgentRun,
            &mut changes,
        );
        changed(&before.cards, after.cards, Change::Card, &mut changes);
        changed(
            &before.requirements,
            after.requirements,
            Change::Requirement,
            &mut changes,
        );
        changes.extend(removed);
        Transition {
            changes,
            effects: self.effects,
        }
    }

    pub fn set_state(&mut self, thread: ThreadId, state: ThreadState) -> Handled {
        let now = self.now;
        let row = self.thread_mut(thread)?;
        row.state = state;
        row.updated_at = now;
        Ok(())
    }

    /// Back in the queue, together with the session that goes on (`T-TH-07`, `T-SE-03`).
    pub fn queue(&mut self, thread: ThreadId) -> Handled {
        if let Some(session) = self.board.live_session(thread).map(|session| session.id) {
            self.session_mut(session)?.state = SessionState::Waiting;
        }
        self.set_state(thread, ThreadState::Waiting)
    }

    pub fn thread_of(&self, run: AgentRunId) -> Result<(SessionId, ThreadId), Ignored> {
        let session = self.step_run(self.agent_run(run)?.step_run)?.session;
        Ok((session, self.session(session)?.thread))
    }

    pub fn session_for(&self, thread: ThreadId, studio: StudioKind) -> Option<SessionId> {
        self.board
            .current_sessions(thread)
            .find(|session| session.studio == studio)
            .map(|session| session.id)
    }

    pub fn steps(&self, session: SessionId) -> &[StepSetup] {
        self.board
            .sessions
            .get(&session)
            .and_then(|session| session.setup.as_ref())
            .map_or(&[], |setup| &setup.studio.steps)
    }

    /// The position after the last step is Moon's own: it brings the branch up to date and runs the
    /// tests when no configured step did (`FR-MRG-01.AC3`).
    pub fn step_setup(&self, session: SessionId, step: usize) -> StepSetup {
        self.steps(session)
            .get(step)
            .cloned()
            .unwrap_or_else(|| StepSetup {
                name: "Update from main".into(),
                action: StepAction::Moon {
                    task: MoonTask::UpdateFromBase,
                    agent: String::new(),
                    instruction: String::new(),
                },
                check: None,
                run_project_tests: true,
            })
    }

    /// The first step that still has to run. `None` once the session is through.
    pub fn current_step(&self, session: SessionId) -> Option<usize> {
        let count = self.steps(session).len();
        (0..=count).find(|step| match self.board.latest_step_run(session, *step) {
            Some(run) => run.state != StepState::Done,
            None => *step < count,
        })
    }

    /// A new row for a step, which keeps the count of `SBR-08`: that belongs to the check, not to
    /// one run of it.
    pub fn restart_step(&mut self, session: SessionId, step: usize) -> Result<StepRunId, Ignored> {
        let id = StepRunId(self.new_id());
        let last = self.board.latest_step_run(session, step);
        let row = StepRun {
            id,
            session,
            step,
            attempt: last.map_or(1, |run| run.attempt + 1),
            state: StepState::NotStarted,
            times_sent_back: last.map_or(0, |run| run.times_sent_back),
            problems: Vec::new(),
            command: None,
            commit_after: None,
        };
        self.board.step_runs.insert(id, row);
        Ok(id)
    }

    /// Marks the live runs of these sessions as lost and returns them, for `StopAgentRuns`. Runs
    /// that never started stay queued unless `also_queued`.
    pub fn lose_runs(
        &mut self,
        also_queued: bool,
        of_session: impl Fn(&Session) -> bool,
    ) -> Vec<AgentRunId> {
        let mut stopped = Vec::new();
        let board = &mut self.board;
        for run in board.agent_runs.values_mut() {
            let ours = board
                .step_runs
                .get(&run.step_run)
                .and_then(|step| board.sessions.get(&step.session))
                .is_some_and(&of_session);
            if ours && run.is_live() {
                stopped.push(run.id);
                run.state = AgentRunState::Lost;
            } else if ours && also_queued && run.state == AgentRunState::Queued {
                run.state = AgentRunState::Lost;
            }
        }
        stopped
    }

    pub fn stop_runs(&mut self, runs: Vec<AgentRunId>) {
        if !runs.is_empty() {
            self.effects.push(Effect::StopAgentRuns(runs));
        }
    }

    /// One line from Moon in the thread.
    pub fn say(&mut self, thread: ThreadId, text: String) -> Handled {
        let project = self.thread(thread)?.project;
        self.add_message(project, Some(thread), MessageFrom::Moon, text);
        Ok(())
    }

    pub fn add_message(
        &mut self,
        project: ProjectId,
        thread: Option<ThreadId>,
        from: MessageFrom,
        text: String,
    ) -> MessageId {
        let id = MessageId(self.new_id());
        self.board.messages.insert(
            id,
            Message {
                id,
                project,
                thread,
                from,
                text,
                attachments: Vec::new(),
                at: self.now,
                state: MessageState::Handled,
                created_threads: Vec::new(),
                card: None,
            },
        );
        id
    }
}

fn changed<K: Ord, V: PartialEq>(
    before: &BTreeMap<K, V>,
    after: BTreeMap<K, V>,
    change: fn(V) -> Change,
    changes: &mut Vec<Change>,
) {
    changes.extend(
        after
            .into_iter()
            .filter(|(id, row)| before.get(id) != Some(row))
            .map(|(_, row)| change(row)),
    );
}
