//! What happens to a whole thread: the table `T-TH-*`.

use std::path::PathBuf;

use super::draft::{Draft, Handled};
use super::{Effect, Ignored, MergeResult};
use crate::board::{Board, Change};
use crate::config::{AgentWork, MoonTask, StepAction};
use crate::model::*;
use crate::outcome::{OutcomeResult, Problem};
use crate::policy::GateBlock;

pub(super) struct ThreadPlan {
    pub name: String,
    pub route: Vec<StudioKind>,
    pub reason: String,
    pub left_out: Vec<LeftOutStudio>,
}

const DELETED: &str = "The thread was deleted.";
/// `FR-THR-06.AC2`.
const UNDO_TIME: Millis = 9_000;
/// When the CLI gives no time (`FR-LIM-01.AC2`).
const LIMIT_RETRY: Millis = 30 * 60 * 1_000;

/// Whether a `Tick` can have something to do. It comes every second, so this copies nothing.
pub(super) fn something_waits(board: &Board, now: Millis) -> bool {
    board
        .threads
        .values()
        .any(|thread| undo_is_over(thread, now) || limit_is_over(thread, now))
        || board
            .agent_runs
            .values()
            .any(|run| run.state == AgentRunState::Queued)
}

fn undo_is_over(thread: &Thread, now: Millis) -> bool {
    matches!(thread.state, ThreadState::Deleted { at, .. } if now >= at + UNDO_TIME)
}

fn limit_is_over(thread: &Thread, now: Millis) -> bool {
    match &thread.state {
        ThreadState::Paused {
            reason: PauseReason::Limit { until, .. },
        } => now >= until.unwrap_or(thread.updated_at + LIMIT_RETRY),
        _ => false,
    }
}

/// `SBR-05` and `SBR-06`.
fn check_route(route: &[StudioKind], left_out: &[LeftOutStudio]) -> Handled {
    if !route.is_sorted_by(|one, next| one < next) {
        return Err(Ignored("the Studios of a route have a fixed order"));
    }
    if !route.contains(&StudioKind::Build) || !route.contains(&StudioKind::Release) {
        return Err(Ignored("Build and Release cannot be left out"));
    }
    let person_left_test_out = left_out
        .iter()
        .any(|left| left.studio == StudioKind::Test && left.by_person);
    if !route.contains(&StudioKind::Test) && !person_left_test_out {
        return Err(Ignored("only the person can leave Test out"));
    }
    Ok(())
}

impl Draft<'_> {
    /// `T-TH-01`, and with `later` `T-TH-02`.
    pub fn create_thread(
        &mut self,
        project: ProjectId,
        message: MessageId,
        words: String,
        plan: ThreadPlan,
        later: bool,
    ) -> Handled {
        check_route(&plan.route, &plan.left_out)?;
        let state = if later {
            ThreadState::Later {
                reason: LaterReason::SavedByRequest,
            }
        } else {
            ThreadState::Waiting
        };
        let id = self.add_thread(project, state, plan)?;
        self.other_changes.push(Change::ThreadWords(ThreadWords {
            thread: id,
            version: 1,
            message,
            text: words,
            frame: None,
        }));
        if let Some(message) = self.board.messages.get_mut(&message) {
            message.created_threads.push(id);
        }
        if !later {
            self.open_next_session(id, None)?;
        }
        Ok(())
    }

    fn add_thread(
        &mut self,
        project: ProjectId,
        state: ThreadState,
        plan: ThreadPlan,
    ) -> Result<ThreadId, Ignored> {
        let id = ThreadId(self.new_id());
        let now = self.now;
        let row = self.project_mut(project)?;
        let number = row.next_thread_number;
        row.next_thread_number += 1;
        self.board.threads.insert(
            id,
            Thread {
                id,
                project,
                number,
                name: plan.name,
                state,
                route: plan.route,
                route_reason: plan.reason,
                left_out: plan.left_out,
                branch: None,
                base_commit: None,
                worktree: None,
                version: 1,
                created_at: now,
                updated_at: now,
            },
        );
        Ok(id)
    }

    /// `T-TH-13`. For a `Done` thread the engine loads `Store::finished_thread` first, so that its
    /// requirements are tested again too (`FR-ROUTE-05.AC3`).
    pub fn request_change(
        &mut self,
        thread: ThreadId,
        message: MessageId,
        words: String,
        frame: Option<PathBuf>,
        mut route: Vec<StudioKind>,
    ) -> Handled {
        let row = self.thread(thread)?;
        let new_version = match row.state {
            ThreadState::Ready => false,
            ThreadState::Done { .. } => true,
            _ => return Err(Ignored("only a ready or finished thread takes a change")),
        };
        route.retain(|studio| *studio != StudioKind::Research);
        check_route(&route, &row.left_out)?;
        let first = route.first().copied().unwrap_or(StudioKind::Build);
        self.withdraw_card(thread, "You asked for a change.");
        self.drop_sessions(thread, |session| new_version || session.studio >= first);
        if new_version {
            self.next_version(thread)?;
        } else {
            self.forget_results(thread);
        }
        let row = self.thread_mut(thread)?;
        row.route = route;
        let version = row.version;
        self.other_changes.push(Change::ThreadWords(ThreadWords {
            thread,
            version,
            message,
            text: words,
            frame,
        }));
        self.set_state(thread, ThreadState::Waiting)?;
        self.open_next_session(thread, None)?;
        Ok(())
    }

    /// The merge took the branch and the worktree away, and the results of the last version prove
    /// nothing about this one (`SBR-18`).
    fn next_version(&mut self, thread: ThreadId) -> Handled {
        let row = self.thread_mut(thread)?;
        let old = row.version;
        row.version += 1;
        row.branch = None;
        row.worktree = None;
        row.base_commit = None;
        let kept: Vec<_> = self
            .board
            .requirements
            .values()
            .filter(|row| row.thread == thread && row.thread_version == old)
            .filter(|row| row.result != RequirementResult::LeftOut)
            .cloned()
            .collect();
        for mut requirement in kept {
            requirement.id = RequirementId(self.new_id());
            requirement.thread_version = old + 1;
            requirement.result = RequirementResult::NotRun;
            requirement.evidence.clear();
            self.board.requirements.insert(requirement.id, requirement);
        }
        Ok(())
    }

    /// The code changes again, so what was seen before no longer counts (`SBR-15`).
    pub fn forget_results(&mut self, thread: ThreadId) {
        let version = self.board.threads.get(&thread).map(|thread| thread.version);
        for requirement in self.board.requirements.values_mut() {
            if requirement.thread == thread
                && Some(requirement.thread_version) == version
                && requirement.result != RequirementResult::LeftOut
            {
                requirement.result = RequirementResult::NotRun;
                requirement.evidence.clear();
            }
        }
    }

    /// `FR-THR-03`. An answer to a question comes as `CardAnswered`, so here the words are a note:
    /// the next step reads them.
    pub fn add_words(&mut self, thread: ThreadId, message: MessageId, words: String) -> Handled {
        let row = self.thread(thread)?;
        let version = row.version;
        let reply = match row.state {
            ThreadState::Later { .. } => "Added to the note.",
            ThreadState::Waiting | ThreadState::Working | ThreadState::Paused { .. } => {
                "Noted. The next step reads it."
            }
            ThreadState::NeedsYou => "Noted. The card still waits for your answer.",
            ThreadState::Ready
            | ThreadState::Merging
            | ThreadState::Done { .. }
            | ThreadState::Deleted { .. } => {
                return Err(Ignored("this thread takes a change, not a note"));
            }
        };
        self.other_changes.push(Change::ThreadWords(ThreadWords {
            thread,
            version,
            message,
            text: words.clone(),
            frame: None,
        }));
        let stuck = self
            .board
            .open_card(thread)
            .is_some_and(|card| matches!(card.body, CardBody::Stuck { .. }));
        let reply = if stuck {
            // The one card that words take away: they say how to go on (`FR-CARD-07.AC4`).
            self.withdraw_card(thread, "You wrote how to fix it.");
            self.fix_as_told(thread, words)?;
            "Build runs again with your words."
        } else {
            reply
        };
        // Main Agent answers what it was sent; Moon answers what was typed in the thread itself.
        let typed_here = self
            .board
            .messages
            .get(&message)
            .is_some_and(|message| message.thread == Some(thread));
        if typed_here {
            self.say(thread, reply.into())?;
        }
        Ok(())
    }

    /// The person starts a saved thread (`T-TH-03`), or the engine gives a waiting one its slot
    /// (`T-TH-04`).
    pub fn start(&mut self, thread: ThreadId) -> Handled {
        match self.thread(thread)?.state {
            ThreadState::Later { .. } => {
                // `CleanUp` removed the directory when the thread was put aside.
                self.thread_mut(thread)?.worktree = None;
                self.set_state(thread, ThreadState::Waiting)?;
                if !self.open_next_session(thread, None)? {
                    self.update_from_base_again(thread)?;
                }
                Ok(())
            }
            ThreadState::Waiting => self.take_slot(thread),
            _ => Err(Ignored("the thread does not wait to be started")),
        }
    }

    /// `T-TH-14`. Threads in the list that neither work nor wait stay as they are
    /// (`FR-CTRL-02.AC2`).
    pub fn pause(&mut self, threads: &[ThreadId], reason: PauseReason) -> Handled {
        for thread in threads {
            let state = self.board.threads.get(thread).map(|thread| &thread.state);
            if let Some(ThreadState::Waiting | ThreadState::Working) = state {
                let stopped = self.park(*thread, reason.clone())?;
                self.stop_runs(stopped);
            }
        }
        Ok(())
    }

    /// Returns the runs whose processes have to go.
    fn park(&mut self, thread: ThreadId, reason: PauseReason) -> Result<Vec<AgentRunId>, Ignored> {
        let stopped = self.lose_runs(false, |session| session.thread == thread);
        if let Some(session) = self.board.live_session(thread).map(|session| session.id) {
            self.session_mut(session)?.state = SessionState::Paused;
        }
        self.set_state(thread, ThreadState::Paused { reason })?;
        Ok(stopped)
    }

    /// `T-TH-15`.
    pub fn resume(&mut self, threads: &[ThreadId]) -> Handled {
        for thread in threads {
            let state = self.board.threads.get(thread).map(|thread| &thread.state);
            if let Some(ThreadState::Paused { .. }) = state {
                self.queue(*thread)?;
            }
        }
        Ok(())
    }

    /// `T-TH-16`.
    pub fn keep_for_later(&mut self, thread: ThreadId, reason: LaterReason) -> Handled {
        match self.thread(thread)?.state {
            ThreadState::Waiting
            | ThreadState::Working
            | ThreadState::NeedsYou
            | ThreadState::Ready
            | ThreadState::Paused { .. } => {}
            _ => return Err(Ignored("the thread cannot be put aside now")),
        }
        self.withdraw_card(thread, "The thread is kept for later.");
        self.drop_sessions(thread, |session| session.state != SessionState::Done);
        self.set_state(thread, ThreadState::Later { reason })?;
        self.effects.push(Effect::CleanUp {
            thread,
            drop_branch: false,
        });
        Ok(())
    }

    /// `T-TH-17`.
    pub fn delete(&mut self, thread: ThreadId) -> Handled {
        let at = self.now;
        let before = match self.thread(thread)?.state.clone() {
            ThreadState::Merging => return Err(Ignored("a merge cannot be interrupted")),
            ThreadState::Deleted { before, .. } => before,
            before => {
                self.withdraw_card(thread, DELETED);
                let stopped = self.lose_runs(false, |session| session.thread == thread);
                self.stop_runs(stopped);
                Box::new(before)
            }
        };
        self.set_state(thread, ThreadState::Deleted { at, before })
    }

    /// `T-TH-18`. A withdrawn card stays withdrawn, so a card that still makes sense comes back as
    /// a new one. A permission request died with its agent.
    pub fn undo_delete(&mut self, thread: ThreadId) -> Handled {
        let ThreadState::Deleted { before, .. } = self.thread(thread)?.state.clone() else {
            return Err(Ignored("the thread is not deleted"));
        };
        if matches!(*before, ThreadState::Working | ThreadState::Waiting) {
            return self.queue(thread);
        }
        let had_card = matches!(*before, ThreadState::NeedsYou | ThreadState::Ready);
        self.set_state(thread, *before)?;
        if !had_card || self.board.open_card(thread).is_some() {
            return Ok(());
        }
        let last = self
            .board
            .cards
            .values()
            .rfind(|card| {
                card.thread == Some(thread) && card.withdrawn_because.as_deref() == Some(DELETED)
            })
            .cloned();
        match last {
            Some(card) if !matches!(card.body, CardBody::Allow(_)) => {
                self.open_card(thread, card.session, card.body)
            }
            _ => self.queue(thread),
        }
    }

    pub fn worktree_ready(
        &mut self,
        thread: ThreadId,
        path: PathBuf,
        branch: String,
        base: String,
    ) -> Handled {
        let row = self.thread_mut(thread)?;
        if row.worktree.is_some() {
            return Err(Ignored("the thread already has a worktree"));
        }
        row.worktree = Some(path);
        row.branch = Some(branch);
        row.base_commit = Some(base);
        match row.state {
            ThreadState::Working => self.go_on(thread),
            // It was put aside while Moon prepared the folder.
            ThreadState::Later { .. } | ThreadState::Done { .. } => {
                self.effects.push(Effect::CleanUp {
                    thread,
                    drop_branch: false,
                });
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub fn worktree_failed(
        &mut self,
        thread: ThreadId,
        error: ErrorCode,
        log_tail: String,
    ) -> Handled {
        let row = self.thread(thread)?;
        if row.state != ThreadState::Working {
            return Err(Ignored("the thread is not being prepared"));
        }
        if row.worktree.is_some() {
            if error != ErrorCode::E17 {
                return Err(Ignored("the thread already has a worktree"));
            }
            let lost = self.lose_runs(false, |session| session.thread == thread);
            self.stop_runs(lost);
            self.thread_mut(thread)?.worktree = None;
            self.effects.push(Effect::RebuildWorktree(thread));
            return Ok(());
        }
        let install = self.project(row.project)?.setup.install.clone();
        let sentence = match (error, install) {
            (ErrorCode::E17, _) => format!("The branch of #{} is gone.", row.number),
            (ErrorCode::E16, _) => "Your computer is out of space.".into(),
            (_, Some(install)) => format!(
                "Moon could not prepare the folder of #{} with `{}`.",
                row.number, install.command
            ),
            (_, None) => format!("Moon could not prepare the folder of #{}.", row.number),
        };
        self.stop_with_card(thread, error, sentence, log_tail)
    }

    /// Nothing of the code is left, so Build starts from the base again. The documents are in the
    /// database.
    pub fn start_over(&mut self, thread: ThreadId) -> Handled {
        self.drop_sessions(thread, |session| session.studio >= StudioKind::Build);
        self.forget_results(thread);
        let row = self.thread_mut(thread)?;
        row.branch = None;
        row.base_commit = None;
        self.set_state(thread, ThreadState::Waiting)?;
        self.open_next_session(thread, None)?;
        Ok(())
    }

    /// `T-TH-12`, for every ready thread that was checked against an older base. Undo must not
    /// bring an old Ready card back either.
    pub fn base_moved(&mut self, project: ProjectId, to: &str) -> Handled {
        let stale: Vec<_> = self
            .board
            .threads
            .values()
            .filter(|thread| thread.project == project)
            .filter(|thread| match &thread.state {
                ThreadState::Deleted { before, .. } => **before == ThreadState::Ready,
                state => *state == ThreadState::Ready,
            })
            .filter(|thread| {
                self.board.open_card(thread.id).is_none_or(
                    |card| !matches!(&card.body, CardBody::Ready(ready) if ready.base == to),
                )
            })
            .map(|thread| (thread.id, thread.state.clone()))
            .collect();
        for (thread, state) in stale {
            self.release_again(thread, "main changed, so Release runs again.")?;
            if let ThreadState::Deleted { at, .. } = state {
                let before = Box::new(ThreadState::Waiting);
                self.set_state(thread, ThreadState::Deleted { at, before })?;
            }
        }
        Ok(())
    }

    fn release_again(&mut self, thread: ThreadId, because: &str) -> Handled {
        self.withdraw_card(thread, because);
        self.update_from_base_again(thread)
    }

    /// Only the update and the tests run again; the steps after it keep their results
    /// (`FR-MRG-04.AC4`).
    fn update_from_base_again(&mut self, thread: ThreadId) -> Handled {
        let release = self
            .session_for(thread, StudioKind::Release)
            .ok_or(Ignored("the thread has no Release session"))?;
        let step = self.update_step(release);
        self.restart_step(release, step)?;
        self.reopen(release)?;
        self.set_state(thread, ThreadState::Waiting)
    }

    /// Moon's own step takes the place of a configured one that runs no tests.
    fn update_step(&self, release: SessionId) -> usize {
        let steps = self.steps(release);
        steps
            .iter()
            .position(|step| {
                step.run_project_tests
                    && matches!(
                        step.action,
                        StepAction::Moon {
                            task: MoonTask::UpdateFromBase,
                            ..
                        }
                    )
            })
            .unwrap_or(steps.len())
    }

    /// `E-18`: the commits are part of the thread. A ready thread is checked again.
    pub fn person_committed(&mut self, thread: ThreadId, commits: usize) -> Handled {
        let ready = match self.thread(thread)?.state {
            ThreadState::Later { .. }
            | ThreadState::Merging
            | ThreadState::Done { .. }
            | ThreadState::Deleted { .. } => {
                return Err(Ignored("nothing runs on that branch now"));
            }
            ThreadState::Ready => true,
            _ => false,
        };
        let plural = if commits == 1 { "" } else { "s" };
        self.say(thread, format!("You added {commits} commit{plural}."))?;
        if ready {
            self.release_again(thread, "You added commits, so Release runs again.")?;
            // The recording shows the code from before these commits (`FR-REC-01.AC3`).
            if let Some(release) = self.session_for(thread, StudioKind::Release) {
                for step in 0..self.steps(release).len() {
                    let action = self.step_setup(release, step).action;
                    if matches!(action, StepAction::Agents { does, .. } if does == AgentWork::RecordApp)
                    {
                        self.restart_step(release, step)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// `T-TH-08`, and what to do when the gate of `SBR-14` stays closed.
    pub fn gate_checked(
        &mut self,
        thread: ThreadId,
        blocks: &[GateBlock],
        mut card: ReadyCard,
    ) -> Handled {
        if self.thread(thread)?.state != ThreadState::Working
            || self.board.live_session(thread).is_some()
        {
            return Err(Ignored("the thread does not wait for the merge gate"));
        }
        let has = |block| blocks.contains(&block);
        let test_again = has(GateBlock::TestsNotRun) || has(GateBlock::TestsFailed);
        if has(GateBlock::BaseMoved) || (test_again && !self.tests_passed_on(thread, &card.commit))
        {
            return self.update_from_base_again(thread);
        }
        if test_again || has(GateBlock::AgentsRunning) || has(GateBlock::RequirementsOpen) {
            // Running Release once more would end here again, so the person decides.
            let (session, sentence) = if has(GateBlock::RequirementsOpen) {
                (
                    self.session_for(thread, StudioKind::Test),
                    "Not every requirement was checked.",
                )
            } else {
                (None, "Moon could not confirm that this is ready to merge.")
            };
            let body = CardBody::Stopped {
                error: ErrorCode::Moon,
                sentence: sentence.into(),
                log_tail: String::new(),
            };
            return self.open_card(thread, session, body);
        }
        if has(GateBlock::RepositoryBusy) {
            card.merge_problem = Some(
                "Your folder is in the middle of a merge or rebase. Finish it, then merge.".into(),
            );
        }
        let release = self.session_for(thread, StudioKind::Release);
        self.open_card(thread, release, CardBody::Ready(card))
    }

    fn tests_passed_on(&self, thread: ThreadId, commit: &str) -> bool {
        self.session_for(thread, StudioKind::Release)
            .and_then(|release| {
                self.board
                    .latest_step_run(release, self.update_step(release))
            })
            .and_then(|step| step.command.as_ref())
            .is_some_and(|result| result.commit == commit && result.exit_code == Some(0))
    }

    pub fn merge_ended(&mut self, thread: ThreadId, result: MergeResult) -> Handled {
        if self.thread(thread)?.state != ThreadState::Merging {
            return Err(Ignored("the thread is not being merged"));
        }
        match result {
            MergeResult::Merged { commit } => {
                let at = self.now;
                self.set_state(thread, ThreadState::Done { at })?;
                let row = self.thread(thread)?.clone();
                self.other_changes
                    .push(Change::ThreadVersion(ThreadVersion {
                        thread,
                        version: row.version,
                        merge_commit: Some(commit),
                        merged_at: Some(at),
                        after_merge: None,
                    }));
                if self.project(row.project)?.setup.after_merge.is_some() {
                    self.effects.push(Effect::RunAfterMerge(thread));
                }
                self.effects.push(Effect::CleanUp {
                    thread,
                    drop_branch: true,
                });
                Ok(())
            }
            MergeResult::Refused { sentence } => {
                let (session, mut ready) = self
                    .merge_card(thread)
                    .ok_or(Ignored("the thread has no Ready card"))?;
                ready.merge_problem = Some(sentence);
                self.open_card(thread, session, CardBody::Ready(ready))
            }
            MergeResult::BaseMoved { .. } => self.update_from_base_again(thread),
        }
    }

    /// The card whose Merge button was pressed last.
    fn merge_card(&self, thread: ThreadId) -> Option<(Option<SessionId>, ReadyCard)> {
        self.board
            .cards
            .values()
            .rev()
            .find_map(|card| match (&card.body, &card.answer) {
                (CardBody::Ready(ready), Some(CardAnswer::Merge))
                    if card.thread == Some(thread) =>
                {
                    Some((card.session, ready.clone()))
                }
                _ => None,
            })
    }

    pub fn push_merge(&mut self, thread: ThreadId) {
        if let Some((_, ready)) = self.merge_card(thread) {
            self.effects.push(Effect::Merge {
                thread,
                commit: ready.commit,
                base: ready.base,
            });
        }
    }

    pub fn tick(&mut self) {
        let now = self.now;
        let threads: Vec<_> = self.board.threads.values().cloned().collect();
        for thread in threads {
            if undo_is_over(&thread, now) {
                self.board.remove_thread(thread.id);
                // The code of a finished thread is in the base branch (`FR-THR-06.AC3`).
                if !matches!(&thread.state, ThreadState::Deleted { before, .. } if matches!(**before, ThreadState::Done { .. }))
                {
                    self.effects.push(Effect::CleanUp {
                        thread: thread.id,
                        drop_branch: true,
                    });
                }
            } else if limit_is_over(&thread, now) && self.queue(thread.id).is_err() {
                log::error!(
                    "studio: thread {} left the board during a tick",
                    thread.id.0
                );
            }
        }
    }

    pub fn recover(&mut self) {
        let threads: Vec<_> = self.board.threads.values().cloned().collect();
        for thread in threads {
            if let Err(Ignored(reason)) = self.recover_thread(&thread) {
                log::error!("studio: thread {} was not recovered: {reason}", thread.id.0);
            }
        }
        for message in self.board.messages.values() {
            if message.state == MessageState::Pending {
                self.effects.push(Effect::ReadMessage(message.id));
            }
        }
    }

    fn recover_thread(&mut self, thread: &Thread) -> Handled {
        let id = thread.id;
        let asks = self
            .board
            .open_card(id)
            .is_some_and(|card| matches!(card.body, CardBody::Allow(_)));
        let was_active = match &thread.state {
            ThreadState::Waiting | ThreadState::Working => true,
            // The request lived in the gate of the Moon that closed.
            ThreadState::NeedsYou => asks,
            // Going on by itself would spend the person's quota without asking (`FR-CTRL-04.AC2`,
            // `FR-LIM-03.AC2`).
            ThreadState::Paused { reason } => match reason {
                PauseReason::Offline => true,
                PauseReason::Limit { .. } => limit_is_over(thread, self.now),
                PauseReason::ByPerson | PauseReason::MoonWasClosed => false,
            },
            ThreadState::Merging => {
                self.push_merge(id);
                false
            }
            _ => false,
        };
        if was_active {
            if asks {
                self.withdraw_card(id, "Moon was closed.");
            }
            self.park(id, PauseReason::MoonWasClosed)?;
        } else {
            self.lose_runs(false, |session| session.thread == id);
        }
        Ok(())
    }

    /// `T-SE-10`.
    pub fn drop_sessions(&mut self, thread: ThreadId, which: impl Fn(&Session) -> bool) {
        let dropped = |session: &Session| {
            session.thread == thread && session.state != SessionState::Dropped && which(session)
        };
        let stopped = self.lose_runs(true, dropped);
        self.stop_runs(stopped);
        let now = self.now;
        for session in self.board.sessions.values_mut() {
            if dropped(session) {
                session.state = SessionState::Dropped;
                session.ended_at.get_or_insert(now);
            }
        }
    }

    /// `FR-CARD-07.AC3`: the requirement becomes a saved thread of its own, and Build takes its
    /// code out before this thread goes on.
    pub fn leave_out(&mut self, thread: ThreadId, requirement: RequirementId) -> Handled {
        let row = self
            .board
            .requirements
            .get_mut(&requirement)
            .ok_or(Ignored("the requirement is gone"))?;
        row.result = RequirementResult::LeftOut;
        row.evidence.clear();
        let (number, sentence) = (row.number, row.sentence.clone());
        let from = self.thread(thread)?.clone();
        let saved = self.add_thread(
            from.project,
            ThreadState::Later {
                reason: LaterReason::LeftOut {
                    from: thread,
                    requirement,
                },
            },
            ThreadPlan {
                name: sentence.clone(),
                route: from.route,
                reason: format!("R{number} was left out of #{}.", from.number),
                left_out: from.left_out,
            },
        )?;
        let message = self.add_message(
            from.project,
            Some(thread),
            MessageFrom::Moon,
            format!("R{number} is left out for now. It is saved as a thread of its own."),
        );
        if let Some(message) = self.board.messages.get_mut(&message) {
            message.created_threads.push(saved);
        }
        self.other_changes.push(Change::ThreadWords(ThreadWords {
            thread: saved,
            version: 1,
            message,
            text: sentence.clone(),
            frame: None,
        }));
        let step = self.stuck_step(thread).ok_or(Ignored("no step is stuck"))?;
        self.send_back(
            step,
            vec![Problem {
                place: format!("R{number}"),
                sentence: format!(
                    "This requirement is left out for now. Remove or turn off its code: {sentence}"
                ),
                requirement: Some(number),
            }],
        )?;
        // The step is over for this requirement, and runs once more for the others because the code
        // changes.
        self.step_run_mut(step)?.state = StepState::Done;
        let (session, index) = (self.step_run(step)?.session, self.step_run(step)?.step);
        self.restart_step(session, index)?;
        Ok(())
    }

    /// What the last agent that did its work said about it.
    pub fn last_summary(&self, session: SessionId) -> Option<String> {
        self.board
            .agent_runs
            .values()
            .rev()
            .filter(|run| {
                self.board
                    .step_runs
                    .get(&run.step_run)
                    .is_some_and(|step| step.session == session)
            })
            .filter_map(|run| run.outcome.as_ref())
            .find(|outcome| matches!(outcome.result, OutcomeResult::Done { .. }))
            .map(|outcome| outcome.summary.clone())
    }
}
