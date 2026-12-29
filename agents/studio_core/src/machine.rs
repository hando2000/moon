//! The state machine and the scheduler.
//!
//! `handle` is pure: it reads no clock, disk or network. It returns a `Transition`; the engine
//! writes `changes` in one transaction, applies them to the `Board`, and only then carries out
//! `effects`. After a crash in between, `recover` works out what is left to do from the saved
//! state, so there is no table of pending effects.

use std::path::PathBuf;

use crate::board::{Board, Change};
use crate::model::*;
use crate::outcome::RunEnd;

/// New ids, allocated by the engine (counting on from the database) so that `handle` stays pure.
pub trait NewIds {
    fn next(&mut self) -> i64;
}

#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub changes: Vec<Change>,
    pub effects: Vec<Effect>,
}

/// The event does not fit the current state, such as a second press on Merge. The engine logs it
/// and moves on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ignored(pub &'static str);

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    // From Main Agent, after the tools have checked the arguments.
    ThreadRequested {
        project: ProjectId,
        message: MessageId,
        name: String,
        words: String,
        route: Vec<StudioKind>,
        reason: String,
        left_out: Vec<LeftOutStudio>,
        later: bool,
    },
    ChangeRequested {
        thread: ThreadId,
        message: MessageId,
        words: String,
        frame: Option<PathBuf>,
        route: Vec<StudioKind>,
    },
    WordsAdded {
        thread: ThreadId,
        message: MessageId,
        words: String,
    },
    // From the person.
    CardAnswered {
        card: CardId,
        answer: CardAnswer,
    },
    Start(ThreadId),
    Pause(Vec<ThreadId>, PauseReason),
    Resume(Vec<ThreadId>),
    KeepForLater(ThreadId),
    Delete(ThreadId),
    UndoDelete(ThreadId),
    // From the engine.
    WorktreeReady {
        thread: ThreadId,
        path: PathBuf,
        branch: String,
        base: String,
    },
    WorktreeFailed {
        thread: ThreadId,
        error: ErrorCode,
        log_tail: String,
    },
    AgentRunStarted {
        run: AgentRunId,
        native_session: Option<String>,
    },
    AgentRunAsks {
        run: AgentRunId,
        card: AllowCard,
    },
    AgentRunEnded {
        run: AgentRunId,
        end: RunEnd,
        tokens_in: Option<i64>,
        tokens_out: Option<i64>,
    },
    /// After Moon has audited and committed. `commit` is empty when there was nothing to commit.
    WorkCommitted {
        run: AgentRunId,
        commit: Option<String>,
    },
    CommandEnded {
        step: StepRunId,
        result: CommandResult,
    },
    BranchUpdated {
        step: StepRunId,
        result: UpdateResult,
    },
    BaseMoved {
        project: ProjectId,
        to: String,
    },
    PersonCommitted {
        thread: ThreadId,
        commits: usize,
    },
    GateChecked {
        thread: ThreadId,
        blocks: Vec<crate::policy::GateBlock>,
        card: ReadyCard,
    },
    MergeEnded {
        thread: ThreadId,
        result: MergeResult,
    },
    /// Every second while something waits for a time: Undo running out, a usage limit resetting.
    Tick,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateResult {
    AlreadyCurrent,
    Merged { commit: String },
    Conflict { files: Vec<PathBuf> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeResult {
    Merged {
        commit: String,
    },
    /// Nothing changed. `sentence` is shown on the Ready card.
    Refused {
        sentence: String,
    },
    /// The base moved on between the check and the write.
    BaseMoved {
        to: String,
    },
}

/// Every effect can run again with the same arguments without harm.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    PrepareWorktree(ThreadId),
    StartAgentRun(AgentRunId),
    /// Sends Stop, waits 3 seconds, then kills the whole process group (`FR-CTRL-02.AC1` allows 5
    /// seconds).
    StopAgentRuns(Vec<AgentRunId>),
    /// The person's decision on a request that is waiting in the gate.
    AnswerPermission {
        run: AgentRunId,
        allow: bool,
        always_in_project: bool,
    },
    CommitWork(AgentRunId),
    RunProjectTests(StepRunId),
    UpdateFromBase(StepRunId),
    CheckGate(ThreadId),
    Merge {
        thread: ThreadId,
        commit: String,
        base: String,
    },
    RunAfterMerge(ThreadId),
    /// Rebuilds the worktree from its branch when the directory is gone (`E-17`). Never used to
    /// throw away unfinished work: running a step again uses the directory as it is (ADR-33).
    RebuildWorktree(ThreadId),
    /// Removes the worktree. With `drop_branch`, the branch tip moves to a ref that is kept for 30
    /// days (ADR-29).
    CleanUp {
        thread: ThreadId,
        drop_branch: bool,
    },
    ReadMessage(MessageId),
    TellMainAgent {
        thread: ThreadId,
        sentence: String,
    },
    Notify(CardId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub threads_at_once: usize,
    /// `min(limit - running Orbit sessions, limit - 1)`, at least 0. With a limit of 1 it is 1
    /// while Orbit is idle (`SBR-11`, ADR-26).
    pub agent_places: usize,
}

/// The functions of the state machine.
pub trait Machine {
    fn handle(
        board: &Board,
        event: Event,
        limits: Limits,
        now: Millis,
        ids: &mut dyn NewIds,
    ) -> Result<Transition, Ignored>;

    /// Called once after the database is opened. Everything that was running becomes `Lost` or
    /// `Paused{MoonWasClosed}`; a `Merging` thread gets a new `Effect::Merge` so that the engine
    /// can settle it (ADR-29).
    fn recover(board: &Board, now: Millis, ids: &mut dyn NewIds) -> Transition;

    /// The threads that get the next free slots, in the order of `SBR-10`.
    fn next_threads(board: &Board, limits: Limits) -> Vec<ThreadId>;
}
