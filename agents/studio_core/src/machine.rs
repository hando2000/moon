//! The state machine and the scheduler.
//!
//! `handle` is pure: it reads no clock, disk or network. It returns a `Transition`; the engine
//! writes `changes` in one transaction, applies them to the `Board`, and only then carries out
//! `effects`. After a crash in between, `recover` works out what is left to do from the saved
//! state, so there is no table of pending effects.
//!
//! What the engine has to know beyond the types:
//!
//! - **Giving out slots.** After every event the engine asks `next_threads`. For each thread it
//!   writes the copy of the configuration into the waiting session when `Session::setup` is empty
//!   (`SBR-12`), then sends `Event::Start`. Nothing else moves a thread from `Waiting` to
//!   `Working`.
//! - **Preparing.** `PrepareWorktree` can come for a thread that already has a branch, after "Keep
//!   for later" or after the person corrected a command. It then uses that branch, and that
//!   directory if it is still there.
//! - **What to fix.** `StepRun::problems` of a step that runs again is what it has to fix. On the
//!   step that found them, the same field is what it found.
//! - **`CommandEnded`** has three senders. The project's tests; a commit hook that refused the
//!   work, instead of `WorkCommitted`; and the project's start command that did not bring the app
//!   up during `run_in_app` (`E-15`), recognized by its text while the agent is still running.
//! - **A second permission request** while a card is open leaves the run in
//!   `WaitingForPermission`. The engine still holds the request and sends `AgentRunAsks` again
//!   once the thread has no open card (`SBR-07`). `AnswerPermission` is about the card answered
//!   last, and `CommitWork` asks only about files that have no answer yet. A request that is
//!   ignored gets the answer no.
//! - **A thread that stops working** stops its command too. The engine never sends the result of
//!   a command that it stopped: the step asks again under the same id.
//! - **A hook that refuses** the work of one agent speaks for everything not committed yet, and
//!   the step goes back once all its tasks are written. The engine commits one work at a time.
//! - **`CleanUp` without `drop_branch`** commits what is not saved yet before it removes the
//!   directory.
//! - **`Delete` on a deleted thread** starts the time for Undo again: the pointer is on the toast.
//! - **`RemoveThread` comes with `CleanUp`**, so the engine reads the worktree and the branch
//!   before it applies the change.
//! - **Cards without a list of answers.** On a Conflict card `Option { index: 0 }` is "Let Build
//!   solve it" and `TryAgain` is "I solved it". On a Build card the options are "Build it" and
//!   "Keep for later". On a Look card `Option { index: 0 }` is "Continue". Starting git after
//!   `StartGit`, and the new Project card after it, are the engine's.

mod cards;
mod draft;
mod steps;
mod threads;

use std::cmp::Reverse;
use std::path::PathBuf;

use crate::board::{Board, Change};
use crate::model::*;
use crate::outcome::RunEnd;
use draft::Draft;
use threads::ThreadPlan;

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
/// and moves on. An event that fits but changes nothing gives an empty `Transition` instead.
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

pub fn handle(
    board: &Board,
    event: Event,
    limits: Limits,
    now: Millis,
    ids: &mut dyn NewIds,
) -> Result<Transition, Ignored> {
    if event == Event::Tick && !threads::something_waits(board, now) {
        return Err(Ignored("nothing is due"));
    }
    let mut draft = Draft::new(board, limits, now, ids);
    match event {
        Event::ThreadRequested {
            project,
            message,
            name,
            words,
            route,
            reason,
            left_out,
            later,
        } => {
            let plan = ThreadPlan {
                name,
                route,
                reason,
                left_out,
            };
            draft.create_thread(project, message, words, plan, later)?
        }
        Event::ChangeRequested {
            thread,
            message,
            words,
            frame,
            route,
        } => draft.request_change(thread, message, words, frame, route)?,
        Event::WordsAdded {
            thread,
            message,
            words,
        } => draft.add_words(thread, message, words)?,
        Event::CardAnswered { card, answer } => draft.answer_card(card, answer)?,
        Event::Start(thread) => draft.start(thread)?,
        Event::Pause(threads, reason) => draft.pause(&threads, reason)?,
        Event::Resume(threads) => draft.resume(&threads)?,
        Event::KeepForLater(thread) => draft.keep_for_later(thread, LaterReason::PutAside)?,
        Event::Delete(thread) => draft.delete(thread)?,
        Event::UndoDelete(thread) => draft.undo_delete(thread)?,
        Event::WorktreeReady {
            thread,
            path,
            branch,
            base,
        } => draft.worktree_ready(thread, path, branch, base)?,
        Event::WorktreeFailed {
            thread,
            error,
            log_tail,
        } => draft.worktree_failed(thread, error, log_tail)?,
        Event::AgentRunStarted {
            run,
            native_session,
        } => draft.agent_run_started(run, native_session)?,
        Event::AgentRunAsks { run, card } => draft.agent_run_asks(run, card)?,
        Event::AgentRunEnded {
            run,
            end,
            tokens_in,
            tokens_out,
        } => draft.agent_run_ended(run, end, tokens_in, tokens_out)?,
        Event::WorkCommitted { run, commit } => draft.work_committed(run, commit)?,
        Event::CommandEnded { step, result } => draft.command_ended(step, result)?,
        Event::BranchUpdated { step, result } => draft.branch_updated(step, result)?,
        Event::BaseMoved { project, to } => draft.base_moved(project, &to)?,
        Event::PersonCommitted { thread, commits } => draft.person_committed(thread, commits)?,
        Event::GateChecked {
            thread,
            blocks,
            card,
        } => draft.gate_checked(thread, &blocks, card)?,
        Event::MergeEnded { thread, result } => draft.merge_ended(thread, result)?,
        Event::Tick => draft.tick(),
    }
    draft.start_queued_runs();
    draft.tidy_shared_cards();
    Ok(draft.finish())
}

/// Called once after the database is opened. Everything that was running becomes `Lost` or
/// `Paused{MoonWasClosed}`; a `Merging` thread gets a new `Effect::Merge` so that the engine can
/// settle it (ADR-29).
pub fn recover(board: &Board, now: Millis, ids: &mut dyn NewIds) -> Transition {
    let nothing_starts = Limits {
        threads_at_once: 0,
        agent_places: 0,
    };
    let mut draft = Draft::new(board, nothing_starts, now, ids);
    draft.recover();
    draft.tidy_shared_cards();
    draft.finish()
}

/// The threads that get the next free slots, in the order of `SBR-10`. "Furthest" is the position
/// of the Studio in the fixed order, because routes have different lengths. Threads of a project
/// whose commands nobody has confirmed yet wait (`FR-CARD-12.AC4`).
pub fn next_threads(board: &Board, limits: Limits) -> Vec<ThreadId> {
    let working = board
        .threads
        .values()
        .filter(|thread| thread.state == ThreadState::Working)
        .count();
    let mut waiting: Vec<_> = board
        .threads
        .values()
        .filter(|thread| thread.state == ThreadState::Waiting)
        .filter(|thread| {
            board
                .projects
                .get(&thread.project)
                .is_some_and(|project| project.setup.approved_at.is_some())
        })
        .collect();
    waiting.sort_by_key(|thread| slot_order(board, thread));
    waiting
        .into_iter()
        .take(limits.threads_at_once.saturating_sub(working))
        .map(|thread| thread.id)
        .collect()
}

fn slot_order(board: &Board, thread: &Thread) -> (Reverse<StudioKind>, Millis, ThreadId) {
    // Without a session left to run, only the merge gate is ahead.
    let studio = board
        .live_session(thread.id)
        .map_or(StudioKind::Release, |session| session.studio);
    (Reverse(studio), thread.created_at, thread.id)
}
