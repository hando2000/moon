//! How a session goes through its steps: the tables `T-SE-*` and `T-ST-*`.

use std::path::{Component, Path, PathBuf};

use super::draft::{Draft, Handled};
use super::{Effect, Ignored, UpdateResult, slot_order};
use crate::config::{AgentWork, MoonTask, SendBackTo, StepAction, WhenFinished};
use crate::model::*;
use crate::outcome::{CheckedRequirement, Outcome, OutcomeResult, Problem, RunEnd};

/// How often a step that is not a check may send work back (`SBR-09`).
const TIMES_WITHOUT_A_CHECK: i64 = 2;

impl Draft<'_> {
    /// `T-TH-04`, `T-SE-01`.
    pub fn take_slot(&mut self, thread: ThreadId) -> Handled {
        if !super::next_threads(&self.board, self.limits).contains(&thread) {
            return Err(Ignored("no slot is free for this thread"));
        }
        let now = self.now;
        if let Some(session) = self.board.live_session(thread).map(|session| session.id) {
            let row = self.session_mut(session)?;
            if row.setup.is_none() {
                return Err(Ignored("the session has no copy of its configuration yet"));
            }
            row.state = SessionState::Running;
            row.started_at.get_or_insert(now);
        }
        self.set_state(thread, ThreadState::Working)?;
        self.go_on(thread)
    }

    /// Works out from the rows what a thread with a slot does next. Everything it asks for may
    /// already have happened before a pause or a crash.
    pub fn go_on(&mut self, thread: ThreadId) -> Handled {
        let Some(session) = self.board.live_session(thread).map(|session| session.id) else {
            self.effects.push(Effect::CheckGate(thread));
            return Ok(());
        };
        if self.thread(thread)?.worktree.is_none() {
            self.effects.push(Effect::PrepareWorktree(thread));
            return Ok(());
        }
        self.enter_step(session, true)
    }

    /// `T-ST-01`.
    fn enter_step(&mut self, session: SessionId, resuming: bool) -> Handled {
        let Some(step) = self.current_step(session) else {
            return self.finish_session(session);
        };
        let latest = self.board.latest_step_run(session, step);
        let run = match latest.map(|run| (run.id, run.state)) {
            Some((run, StepState::NotStarted | StepState::Running)) => run,
            _ => self.restart_step(session, step)?,
        };
        self.step_run_mut(run)?.state = StepState::Running;
        self.advance(run, resuming)
    }

    /// Called when something about a running step changed, and with `resuming` when the thread got
    /// its slot back.
    fn advance(&mut self, step_run: StepRunId, resuming: bool) -> Handled {
        let (session, step) = (
            self.step_run(step_run)?.session,
            self.step_run(step_run)?.step,
        );
        let thread = self.session(session)?.thread;
        let setup = self.step_setup(session, step);
        let (agent, copies, work) = match setup.action {
            StepAction::Moon {
                task: MoonTask::RunTests,
                ..
            } => return self.run_tests(step_run),
            StepAction::Moon {
                task: MoonTask::UpdateFromBase,
                ..
            } => {
                self.effects.push(Effect::UpdateFromBase(step_run));
                return Ok(());
            }
            StepAction::Agents {
                agent,
                copies,
                does,
                ..
            } => (agent, copies, does),
        };
        if self.ask_next_question(step_run)? {
            return Ok(());
        }
        if self.died_twice(session, step_run) {
            // The second one died while the thread waited for something else.
            let provider = self.board.stopped_provider(session).unwrap_or_default();
            let sentence = died_twice_sentence(provider, &agent);
            return self.stop_with_card(thread, ErrorCode::E01, sentence, String::new());
        }
        if !self.queue_missing_runs(step_run, &agent, copies, work)? {
            let sentence = format!("This Studio has no agent called {agent}.");
            return self.stop_with_card(thread, ErrorCode::Moon, sentence, String::new());
        }
        let mut busy = false;
        let mut uncommitted = Vec::new();
        for run in self.board.runs_of(step_run) {
            busy |= run.is_live() || run.state == AgentRunState::Queued;
            if run.is_uncommitted() {
                uncommitted.push(Effect::CommitWork(run.id));
            }
        }
        if busy || !uncommitted.is_empty() {
            if resuming {
                self.effects.extend(uncommitted);
            }
            return Ok(());
        }
        let mut problems = Vec::new();
        let mut unchecked = Vec::new();
        for outcome in self
            .board
            .runs_of(step_run)
            .filter_map(|run| run.outcome.as_ref())
        {
            match &outcome.result {
                OutcomeResult::NotPassed {
                    problems: found, ..
                } => problems.extend(found.clone()),
                OutcomeResult::Done { checks, .. } if setup.check.is_some() => unchecked.extend(
                    checks
                        .iter()
                        .filter(|check| check.result == RequirementResult::CouldNotCheck)
                        .cloned(),
                ),
                _ => {}
            }
        }
        // A hook refused some of the work. It waited until every task of the step was written.
        if let Some(refused) = self.step_run(step_run)?.command.clone() {
            return self.command_failed(step_run, refused, problems);
        }
        if !problems.is_empty() {
            return self.not_passed(step_run, problems);
        }
        if let Some(first) = unchecked.first() {
            return self.could_not_check(step_run, &agent, first, unchecked.len());
        }
        if setup.run_project_tests {
            return self.run_tests(step_run);
        }
        self.complete_step(step_run)
    }

    /// Without a test command the step passes (`FR-SES-05.AC4`); the Ready card says so.
    fn run_tests(&mut self, step_run: StepRunId) -> Handled {
        let session = self.step_run(step_run)?.session;
        let thread = self.session(session)?.thread;
        let project = self.thread(thread)?.project;
        if self.project(project)?.setup.test.is_none() {
            return self.complete_step(step_run);
        }
        self.effects.push(Effect::RunProjectTests(step_run));
        Ok(())
    }

    /// `T-ST-02`.
    fn complete_step(&mut self, step_run: StepRunId) -> Handled {
        let row = self.step_run_mut(step_run)?;
        row.state = StepState::Done;
        let session = row.session;
        if row.commit_after.is_none() {
            let thread = self.session(session)?.thread;
            let tip = self.branch_tip(thread);
            self.step_run_mut(step_run)?.commit_after = tip;
        }
        self.enter_step(session, false)
    }

    fn branch_tip(&self, thread: ThreadId) -> Option<String> {
        let row = self.board.threads.get(&thread)?;
        self.board
            .step_runs
            .values()
            .rev()
            .filter(|step| {
                self.board
                    .sessions
                    .get(&step.session)
                    .is_some_and(|session| {
                        session.thread == thread && session.version == row.version
                    })
            })
            .find_map(|step| step.commit_after.clone())
            .or_else(|| row.base_commit.clone())
    }

    /// `T-SE-06`, `T-TH-05`.
    fn finish_session(&mut self, session: SessionId) -> Handled {
        let summary = self.last_summary(session);
        let now = self.now;
        let row = self.session_mut(session)?;
        row.state = SessionState::Done;
        row.ended_at = Some(now);
        row.summary = summary.clone();
        let (thread, studio) = (row.thread, row.studio);
        let asks = row
            .setup
            .as_ref()
            .is_some_and(|setup| setup.studio.when_finished == WhenFinished::AskIfBuilt);
        let summary = summary.unwrap_or_else(|| format!("{} is done.", studio_name(studio)));
        self.effects.push(Effect::TellMainAgent {
            thread,
            sentence: summary.clone(),
        });
        if asks {
            let body = CardBody::Build {
                summary,
                recommended: true,
            };
            return self.open_card(thread, Some(session), body);
        }
        if self.open_next_session(thread, Some(studio))? {
            self.set_state(thread, ThreadState::Waiting)
        } else {
            self.effects.push(Effect::CheckGate(thread));
            Ok(())
        }
    }

    /// Makes the next session of the route wait for a slot; `false` when none is left. A session
    /// behind `after` that is already done has seen older work, so it runs again (`SBR-15`).
    pub fn open_next_session(
        &mut self,
        thread: ThreadId,
        after: Option<StudioKind>,
    ) -> Result<bool, Ignored> {
        let row = self.thread(thread)?;
        let version = row.version;
        for studio in row.route.clone() {
            if after.is_some_and(|after| studio <= after) {
                continue;
            }
            let Some(session) = self.session_for(thread, studio) else {
                let id = SessionId(self.new_id());
                self.board.sessions.insert(
                    id,
                    Session {
                        id,
                        thread,
                        version,
                        studio,
                        state: SessionState::Waiting,
                        setup: None,
                        reads: Vec::new(),
                        times_reopened: 0,
                        summary: None,
                        started_at: None,
                        ended_at: None,
                    },
                );
                return Ok(true);
            };
            match self.session(session)?.state {
                SessionState::OnHold => self.take_off_hold(session)?,
                SessionState::Done if after.is_none() => continue,
                SessionState::Done => {
                    for step in 0..self.steps(session).len() {
                        self.restart_step(session, step)?;
                    }
                    self.reopen(session)?;
                }
                _ => {}
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// `T-SE-08`, once the steps that have to run again are marked.
    pub fn reopen(&mut self, session: SessionId) -> Handled {
        let row = self.session_mut(session)?;
        row.state = SessionState::Waiting;
        row.times_reopened += 1;
        row.summary = None;
        row.ended_at = None;
        Ok(())
    }

    /// `T-SE-09`: the code changed, so commands before the step that found the problem run again,
    /// and so does everything that already ran after it.
    fn take_off_hold(&mut self, session: SessionId) -> Handled {
        let found_by = self.current_step(session).unwrap_or(0);
        for step in 0..=self.steps(session).len() {
            if step == found_by || self.board.latest_step_run(session, step).is_none() {
                continue;
            }
            let setup = self.step_setup(session, step);
            let has_command = setup.run_project_tests
                || matches!(
                    setup.action,
                    StepAction::Moon {
                        task: MoonTask::RunTests,
                        ..
                    }
                );
            if step > found_by || has_command {
                self.restart_step(session, step)?;
            }
        }
        self.session_mut(session)?.state = SessionState::Waiting;
        Ok(())
    }

    /// `T-ST-03` and `T-ST-04`.
    fn not_passed(&mut self, step_run: StepRunId, problems: Vec<Problem>) -> Handled {
        let (session, step) = (
            self.step_run(step_run)?.session,
            self.step_run(step_run)?.step,
        );
        let setup = self.step_setup(session, step);
        let at_most = setup
            .check
            .map_or(TIMES_WITHOUT_A_CHECK, |check| check.at_most);
        let row = self.step_run_mut(step_run)?;
        row.problems = problems.clone();
        if row.times_sent_back < at_most {
            row.times_sent_back += 1;
            return self.send_back(step_run, problems);
        }
        row.state = StepState::Stuck;
        let times = row.times_sent_back + 1;
        let thread = self.session(session)?.thread;
        let version = self.thread(thread)?.version;
        // The person may leave out what the card names, so its sentence is about that very thing.
        let named = problems.iter().find_map(|problem| {
            let requirement = self.requirement(thread, version, problem.requirement)?;
            Some((Some(requirement), problem))
        });
        let first = || problems.first().map(|problem| (None, problem));
        let (requirement, problem) = named.or_else(first).unzip();
        let stronger_model = self.stronger_model(step_run)?;
        let body = CardBody::Stuck {
            step: setup.name,
            requirement: requirement.flatten(),
            times,
            problem: problem
                .map(|problem| problem.sentence.clone())
                .unwrap_or_default(),
            stronger_model,
        };
        self.open_card(thread, Some(session), body)
    }

    /// Nothing failed, so Build is not asked to repair anything (ADR-32).
    fn could_not_check(
        &mut self,
        step_run: StepRunId,
        agent: &str,
        first: &CheckedRequirement,
        count: usize,
    ) -> Handled {
        let sentence = first.sentence.trim_end_matches('.');
        let problem = match count {
            1 => format!("{agent} could not check this: {sentence}."),
            _ => format!(
                "{agent} could not check this: {sentence}, and {} more.",
                count - 1
            ),
        };
        self.stuck_without_failing(step_run, Some(first.requirement), problem)
    }

    /// `times: 0` on the card says that nothing failed: "Try again" runs this very step.
    fn stuck_without_failing(
        &mut self,
        step_run: StepRunId,
        number: Option<i64>,
        problem: String,
    ) -> Handled {
        let row = self.step_run_mut(step_run)?;
        row.state = StepState::Stuck;
        let (session, step) = (row.session, row.step);
        let thread = self.session(session)?.thread;
        let version = self.thread(thread)?.version;
        let body = CardBody::Stuck {
            step: self.step_setup(session, step).name,
            requirement: self.requirement(thread, version, number),
            times: 0,
            problem,
            stronger_model: None,
        };
        self.open_card(thread, Some(session), body)
    }

    fn requirement(
        &self,
        thread: ThreadId,
        version: i64,
        number: Option<i64>,
    ) -> Option<RequirementId> {
        self.board
            .requirements
            .values()
            .find(|row| {
                row.thread == thread && row.thread_version == version && Some(row.number) == number
            })
            .map(|row| row.id)
    }

    /// The step that has to repair what `step_run` found.
    pub fn repaired_by(&self, step_run: StepRunId) -> Result<(SessionId, usize), Ignored> {
        let row = self.step_run(step_run)?;
        let (session, step) = (row.session, row.step);
        if let Some(SendBackTo::Step { name }) = self
            .step_setup(session, step)
            .check
            .map(|check| check.sends_back_to)
            && let Some(target) = self.steps(session)[..step.min(self.steps(session).len())]
                .iter()
                .position(|step| step.name == name)
        {
            return Ok((session, target));
        }
        let row = self.session(session)?;
        let build = match row.studio {
            StudioKind::Build => Some(session),
            studio if studio > StudioKind::Build => self.session_for(row.thread, StudioKind::Build),
            _ => None,
        };
        // A Studio before Build has nobody to send work to but itself.
        let Some(build) = build else {
            return Ok((session, step));
        };
        let writes = self
            .steps(build)
            .iter()
            .position(|step| {
                matches!(
                    step.action,
                    StepAction::Agents {
                        does: AgentWork::WriteCode,
                        ..
                    }
                )
            })
            .unwrap_or(0);
        Ok((build, writes))
    }

    /// Marks the step as sent back and everything from the repairing step on as not started. The
    /// thread goes on at once within a session, and through the queue across sessions.
    pub fn send_back(&mut self, step_run: StepRunId, problems: Vec<Problem>) -> Handled {
        let (target, first) = self.repaired_by(step_run)?;
        let row = self.step_run_mut(step_run)?;
        row.state = StepState::SentBack;
        let (session, step) = (row.session, row.step);
        let thread = self.session(session)?.thread;
        let last = if target == session {
            step.max(first + 1)
        } else {
            self.steps(target).len()
        };
        for step in first..last {
            let run = self.restart_step(target, step)?;
            if step == first {
                self.step_run_mut(run)?.problems = problems.clone();
            }
        }
        if self.session(target)?.studio == StudioKind::Build {
            self.forget_results(thread);
        }
        if target != session {
            self.session_mut(session)?.state = SessionState::OnHold;
            self.reopen(target)?;
        } else if self.thread(thread)?.state == ThreadState::Working {
            return self.enter_step(session, false);
        }
        self.queue(thread)
    }

    pub fn stuck_step(&self, thread: ThreadId) -> Option<StepRunId> {
        let session = self.board.live_session(thread)?;
        self.board
            .step_runs
            .values()
            .rfind(|step| step.session == session.id && step.state == StepState::Stuck)
            .map(|step| step.id)
    }

    fn running_step(&self, step: StepRunId) -> Result<(SessionId, ThreadId), Ignored> {
        let row = self.step_run(step)?;
        let session = self.session(row.session)?;
        if row.state != StepState::Running
            || session.state != SessionState::Running
            || self.thread(session.thread)?.state != ThreadState::Working
        {
            return Err(Ignored("the step does not run now"));
        }
        Ok((session.id, session.thread))
    }

    pub fn command_ended(&mut self, step_run: StepRunId, result: CommandResult) -> Handled {
        let (_, thread) = self.running_step(step_run)?;
        let project = self.thread(thread)?.project;
        let start = self.project(project)?.setup.start.clone();
        let alive = self.board.runs_of(step_run).any(AgentRun::is_live);
        if alive && start.is_some_and(|start| start.command == result.command) {
            return self.app_did_not_start(step_run, result);
        }
        let committing: Vec<_> = self
            .board
            .runs_of(step_run)
            .filter(|run| run.is_uncommitted())
            .map(|run| run.id)
            .collect();
        let passed = result.exit_code == Some(0);
        let unfinished = self
            .board
            .runs_of(step_run)
            .any(|run| run.is_live() || run.state == AgentRunState::Queued);
        let fits = if committing.is_empty() {
            !unfinished
        } else {
            !passed
        };
        if !fits {
            return Err(Ignored("the step does not wait for a command"));
        }
        let row = self.step_run_mut(step_run)?;
        row.command = Some(result.clone());
        if passed {
            // Also what the person committed, which no other row knows about.
            row.commit_after.get_or_insert(result.commit);
            return self.complete_step(step_run);
        }
        if committing.is_empty() {
            return self.command_failed(step_run, result, Vec::new());
        }
        // The agents share one folder, so the next commit takes all of the refused work along.
        let now = self.now;
        for run in committing {
            self.agent_run_mut(run)?.ended_at = Some(now);
        }
        self.advance(step_run, false)
    }

    fn command_failed(
        &mut self,
        step_run: StepRunId,
        result: CommandResult,
        mut problems: Vec<Problem>,
    ) -> Handled {
        let command = result.command;
        let Some(code) = result.exit_code else {
            // Not a red test: there is nothing in the output for an agent to repair.
            let problem = format!("`{command}` took longer than 20 minutes.");
            return self.stuck_without_failing(step_run, None, problem);
        };
        let session = self.step_run(step_run)?.session;
        let thread = self.session(session)?.thread;
        problems.insert(
            0,
            Problem {
                place: command,
                sentence: format!("The command ended with {code}."),
                requirement: None,
            },
        );
        problems.extend(self.merged_meanwhile(session, thread)?);
        self.not_passed(step_run, problems)
    }

    /// "Try again" after a command that took too long: only the command runs again, and for a hook
    /// that is the commit.
    pub fn command_again(&mut self, step_run: StepRunId) -> Handled {
        let row = self.step_run_mut(step_run)?;
        row.state = StepState::NotStarted;
        let command = row.command.take().map(|result| result.command);
        let session = row.session;
        let project = self.thread(self.session(session)?.thread)?.project;
        let test = self.project(project)?.setup.test.as_ref();
        if test.map(|test| &test.command) == command.as_ref() {
            return Ok(());
        }
        for run in self.board.agent_runs.values_mut() {
            if run.step_run == step_run && run.is_done() {
                run.ended_at = None;
            }
        }
        Ok(())
    }

    /// `E-13`: a test that turned red in Release may be about what other threads brought in.
    fn merged_meanwhile(
        &self,
        session: SessionId,
        thread: ThreadId,
    ) -> Result<Vec<Problem>, Ignored> {
        let row = self.thread(thread)?;
        if self.session(session)?.studio != StudioKind::Release {
            return Ok(Vec::new());
        }
        Ok(self
            .board
            .threads
            .values()
            .filter(|other| other.project == row.project)
            .filter(|other| matches!(other.state, ThreadState::Done { at } if at >= row.created_at))
            .map(|other| Problem {
                place: format!("#{} {}", other.number, other.name),
                sentence: "This thread was merged into main in the meantime.".into(),
                requirement: None,
            })
            .collect())
    }

    /// `E-15`: Build gets one try, then the person decides.
    fn app_did_not_start(&mut self, step_run: StepRunId, result: CommandResult) -> Handled {
        let row = self.step_run(step_run)?;
        let (session, step) = (row.session, row.step);
        let since = self.last_stop(session, |error| error == ErrorCode::E15);
        let since = since.map_or(0, |card| card.id.0);
        let tried = self.board.step_runs.values().any(|earlier| {
            earlier.session == session
                && earlier.step == step
                && earlier.id.0 > since
                && earlier.state == StepState::SentBack
                && earlier
                    .command
                    .as_ref()
                    .is_some_and(|earlier| earlier.command == result.command)
        });
        let stopped = self.lose_runs(true, |row| row.id == session);
        self.stop_runs(stopped);
        let log_tail = result.output_tail.clone();
        let problem = Problem {
            place: result.command.clone(),
            sentence: format!("The app does not start.\n{log_tail}"),
            requirement: None,
        };
        let row = self.step_run_mut(step_run)?;
        row.command = Some(result);
        row.problems = vec![problem.clone()];
        if tried {
            // Going on starts a new row, so that Build gets one try after this card too.
            row.state = StepState::Stuck;
            let thread = self.session(session)?.thread;
            let sentence = "The app does not start.".into();
            return self.stop_with_card(thread, ErrorCode::E15, sentence, log_tail);
        }
        self.send_back(step_run, vec![problem])
    }

    pub fn branch_updated(&mut self, step_run: StepRunId, result: UpdateResult) -> Handled {
        let (session, thread) = self.running_step(step_run)?;
        match result {
            UpdateResult::AlreadyCurrent => {}
            UpdateResult::Merged { commit } => {
                self.step_run_mut(step_run)?.commit_after = Some(commit);
            }
            UpdateResult::Conflict { files } => {
                let body = CardBody::Conflict {
                    files,
                    other_thread: None,
                };
                return self.open_card(thread, Some(session), body);
            }
        }
        let step = self.step_run(step_run)?.step;
        if self.step_setup(session, step).run_project_tests {
            self.run_tests(step_run)
        } else {
            self.complete_step(step_run)
        }
    }

    // ----- Agent runs -----

    /// `false` when the configuration does not know the agent.
    fn queue_missing_runs(
        &mut self,
        step_run: StepRunId,
        agent: &str,
        copies: u8,
        work: AgentWork,
    ) -> Result<bool, Ignored> {
        let row = self.step_run(step_run)?;
        let first_attempt = row.attempt == 1;
        let session = row.session;
        let tasks = self.tasks(session);
        let wanted: Vec<Option<TaskAssignment>> = match work {
            // Repairing is one job, whoever wrote the code.
            AgentWork::WriteCode if first_attempt && !tasks.is_empty() => {
                tasks.into_iter().map(Some).collect()
            }
            AgentWork::WriteCode => vec![None],
            _ => vec![None; usize::from(copies.max(1))],
        };
        let mut covered: Vec<_> = self
            .board
            .runs_of(step_run)
            .filter(|run| match run.state {
                AgentRunState::Lost => false,
                AgentRunState::Finished => matches!(
                    run.outcome.as_ref().map(|outcome| &outcome.result),
                    Some(OutcomeResult::Done { .. } | OutcomeResult::NotPassed { .. })
                ),
                _ => true,
            })
            .map(|run| run.task.clone())
            .collect();
        for task in wanted {
            if let Some(index) = covered.iter().position(|covered| *covered == task) {
                covered.swap_remove(index);
                continue;
            }
            let chosen = self
                .session(session)?
                .setup
                .iter()
                .flat_map(|setup| &setup.agents)
                .find(|resolved| resolved.setup.name == agent)
                .map(|resolved| resolved.chosen.clone());
            let Some(chosen) = chosen else {
                return Ok(false);
            };
            let id = AgentRunId(self.new_id());
            self.board.agent_runs.insert(
                id,
                AgentRun {
                    id,
                    step_run,
                    agent: agent.into(),
                    provider: chosen.provider,
                    model: chosen.model,
                    task,
                    state: AgentRunState::Queued,
                    outcome: None,
                    native_session: None,
                    tokens_in: None,
                    tokens_out: None,
                    started_at: None,
                    ended_at: None,
                },
            );
        }
        Ok(true)
    }

    /// The latest list that a "Split into tasks" step of this session gave.
    fn tasks(&self, session: SessionId) -> Vec<TaskAssignment> {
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
            .find_map(|run| match &run.outcome.as_ref()?.result {
                OutcomeResult::Done { tasks, .. } if !tasks.is_empty() => Some(tasks.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Gives free places to queued runs of the working threads, furthest thread first. A step never
    /// runs more agents than its number of copies, and two tasks that name the same file never
    /// overlap (`FR-SES-03`).
    pub fn start_queued_runs(&mut self) {
        let mut places = self
            .limits
            .agent_places
            .saturating_sub(self.board.agents_running());
        let mut threads: Vec<_> = self
            .board
            .threads
            .values()
            // Without a folder, Moon is still building it again.
            .filter(|thread| thread.state == ThreadState::Working && thread.worktree.is_some())
            .collect();
        threads.sort_by_key(|thread| slot_order(&self.board, thread));
        let mut started = Vec::new();
        for thread in threads {
            let Some(session) = self.board.live_session(thread.id) else {
                continue;
            };
            let Some(step) = self
                .board
                .step_runs
                .values()
                .rfind(|step| step.session == session.id && step.state == StepState::Running)
            else {
                continue;
            };
            let copies = match self.step_setup(session.id, step.step).action {
                StepAction::Agents { copies, .. } => usize::from(copies.max(1)),
                StepAction::Moon { .. } => continue,
            };
            let (mut busy, queued): (Vec<_>, Vec<_>) = self
                .board
                .runs_of(step.id)
                .filter(|run| {
                    run.is_live() || run.is_uncommitted() || run.state == AgentRunState::Queued
                })
                .partition(|run| run.state != AgentRunState::Queued);
            let mut running = busy.len();
            for run in queued {
                if places == 0 || running >= copies {
                    break;
                }
                let overlaps = busy.iter().any(|other| share_a_file(run, other));
                // A task that has to wait also holds back later tasks on its files, so the order
                // of the list decides who writes first.
                busy.push(run);
                if !overlaps {
                    started.push(run.id);
                    running += 1;
                    places -= 1;
                }
            }
        }
        for run in started {
            if let Some(row) = self.board.agent_runs.get_mut(&run) {
                row.state = AgentRunState::Running;
                row.started_at = Some(self.now);
                self.effects.push(Effect::StartAgentRun(run));
            }
        }
    }

    pub fn agent_run_started(
        &mut self,
        run: AgentRunId,
        native_session: Option<String>,
    ) -> Handled {
        let row = self.agent_run_mut(run)?;
        if !row.is_live() {
            return Err(Ignored("the agent run is over"));
        }
        row.native_session = native_session;
        Ok(())
    }

    pub fn agent_run_ended(
        &mut self,
        run: AgentRunId,
        end: RunEnd,
        tokens_in: Option<i64>,
        tokens_out: Option<i64>,
    ) -> Handled {
        let now = self.now;
        let (session, thread) = self.thread_of(run)?;
        let row = self.agent_run_mut(run)?;
        let was_live = row.is_live();
        if !was_live && row.state != AgentRunState::Lost {
            return Err(Ignored("the agent run is over"));
        }
        row.tokens_in = tokens_in.or(row.tokens_in);
        row.tokens_out = tokens_out.or(row.tokens_out);
        if !was_live {
            // Moon stopped it; what it used still counts (`SNFR-12`).
            return Ok(());
        }
        let was_asking = row.state == AgentRunState::WaitingForPermission;
        let step_run = row.step_run;
        row.state = AgentRunState::Lost;
        let (agent, provider) = (row.agent.clone(), row.provider.clone());
        if was_asking {
            self.request_is_gone(run, thread)?;
        }
        let working = self.running_step(step_run).is_ok();
        let (code, log_tail) = match end {
            RunEnd::Outcome(outcome) => {
                return self.outcome_arrived(run, step_run, outcome, working);
            }
            RunEnd::Offline => {
                return if working {
                    self.pause(&[thread], PauseReason::Offline)
                } else {
                    Ok(())
                };
            }
            RunEnd::RateLimited { .. } => {
                return if working {
                    let sentence = format!("{} reached its limit.", cli_name(&provider));
                    self.stop_for_provider(thread, ErrorCode::E05, sentence)
                } else {
                    Ok(())
                };
            }
            RunEnd::NeedsSignIn => {
                return if working {
                    let sentence = format!("{} needs you to sign in.", cli_name(&provider));
                    self.stop_for_provider(thread, ErrorCode::E04, sentence)
                } else {
                    Ok(())
                };
            }
            RunEnd::Crashed { stderr_tail, .. } => (ErrorCode::E01, stderr_tail),
            RunEnd::Hung => (ErrorCode::E02, String::new()),
            RunEnd::NoOutcome { last_text } => (ErrorCode::E20, last_text),
            RunEnd::Stopped => (ErrorCode::E01, String::new()),
        };
        // `ended_at` on a lost run says that it died by itself; `died_twice` counts those.
        self.agent_run_mut(run)?.ended_at = Some(now);
        if !working {
            return Ok(());
        }
        if self.died_twice(session, step_run) {
            let sentence = died_twice_sentence(&provider, &agent);
            return self.stop_with_card(thread, code, sentence, log_tail);
        }
        self.advance(step_run, false)
    }

    /// `T-ST-05`. A card that was answered gives the step a new first try.
    fn died_twice(&self, session: SessionId, step_run: StepRunId) -> bool {
        let since = self.last_stop(session, |_| true);
        let since = since.and_then(|card| card.closed_at);
        self.board
            .runs_of(step_run)
            .filter(|run| run.state == AgentRunState::Lost && run.ended_at > since)
            .count()
            >= 2
    }

    /// The last answered Stopped card about one of these errors.
    fn last_stop(&self, session: SessionId, about: impl Fn(ErrorCode) -> bool) -> Option<&Card> {
        self.board
            .cards
            .values()
            .rev()
            .filter(|card| card.session == Some(session) && card.state == CardState::Answered)
            .find(|card| matches!(card.body, CardBody::Stopped { error, .. } if about(error)))
    }

    fn outcome_arrived(
        &mut self,
        run: AgentRunId,
        step_run: StepRunId,
        outcome: Outcome,
        working: bool,
    ) -> Handled {
        let (session, thread) = self.thread_of(run)?;
        let now = self.now;
        let row = self.agent_run_mut(run)?;
        row.state = AgentRunState::Finished;
        row.outcome = Some(outcome.clone());
        let agent = row.agent.clone();
        let is_done = row.is_done();
        if is_done {
            self.effects.push(Effect::CommitWork(run));
        } else if row.unasked_question().is_none() {
            row.ended_at = Some(now);
        }
        let step = self.step_run(step_run)?.step;
        if self.step_setup(session, step).check.is_some()
            && let OutcomeResult::Done { checks, .. } | OutcomeResult::NotPassed { checks, .. } =
                &outcome.result
        {
            self.record_checks(thread, checks)?;
        }
        if !working || is_done {
            return Ok(());
        }
        let refused = self.board.cards.values().any(|card| {
            matches!(&card.body, CardBody::Allow(asked) if asked.agent_run == run)
                && card.answer == Some(CardAnswer::DoNotAllow)
        });
        let (code, sentence) = match outcome.result {
            OutcomeResult::Cannot { .. } if refused => (
                ErrorCode::E21,
                format!("{agent} cannot go on without this."),
            ),
            OutcomeResult::Cannot { reason } => {
                (ErrorCode::Moon, format!("{agent} cannot do this: {reason}"))
            }
            OutcomeResult::NeedsStudio { studio, reason } => (
                ErrorCode::Moon,
                format!("{agent} needs {} first: {reason}", studio_name(studio)),
            ),
            _ => return self.advance(step_run, false),
        };
        self.stop_with_card(thread, code, sentence, outcome.summary)
    }

    /// `SBR-18`: without evidence nothing counts as passed.
    fn record_checks(&mut self, thread: ThreadId, checks: &[CheckedRequirement]) -> Handled {
        let version = self.thread(thread)?.version;
        for check in checks {
            let id = self.requirement(thread, version, Some(check.requirement));
            let Some(row) = id.and_then(|id| self.board.requirements.get_mut(&id)) else {
                continue;
            };
            if row.result == RequirementResult::LeftOut {
                continue;
            }
            row.result = match check.result {
                RequirementResult::Passed if check.evidence.is_empty() => RequirementResult::NotRun,
                result => result,
            };
            row.evidence = check
                .evidence
                .iter()
                .map(|path| {
                    let path = path.clone();
                    let is_picture = path.extension().is_some_and(|extension| {
                        ["png", "jpg", "jpeg", "webp"]
                            .iter()
                            .any(|picture| extension.eq_ignore_ascii_case(picture))
                    });
                    if is_picture {
                        Evidence::Screenshot { path }
                    } else {
                        Evidence::CommandOutput { path }
                    }
                })
                .collect();
        }
        Ok(())
    }

    pub fn work_committed(&mut self, run: AgentRunId, commit: Option<String>) -> Handled {
        let now = self.now;
        let row = self.agent_run_mut(run)?;
        if !row.is_done() {
            return Err(Ignored("this agent run has no work to commit"));
        }
        let step_run = row.step_run;
        // Already set when a hook refused the work of another agent just before.
        row.ended_at = Some(now);
        if commit.is_some() {
            self.step_run_mut(step_run)?.commit_after = commit;
        }
        // The work of a step that was sent back meanwhile is kept, but nobody waits for it.
        if self.running_step(step_run).is_ok() {
            self.advance(step_run, false)
        } else {
            Ok(())
        }
    }

    /// Shows the question of the oldest run that nobody has seen yet. `false` when there is none.
    pub fn ask_next_question(&mut self, step_run: StepRunId) -> Result<bool, Ignored> {
        let next = self
            .board
            .runs_of(step_run)
            .find_map(|run| Some((run.id, run.unasked_question()?)));
        let Some((run, question)) = next else {
            return Ok(false);
        };
        let now = self.now;
        self.agent_run_mut(run)?.ended_at = Some(now);
        let (session, thread) = self.thread_of(run)?;
        self.open_card(thread, Some(session), question)?;
        Ok(true)
    }
}

fn share_a_file(one: &AgentRun, other: &AgentRun) -> bool {
    match (&one.task, &other.task) {
        (Some(one), Some(other)) => {
            let others: Vec<_> = other.files.iter().map(|file| plain_path(file)).collect();
            one.files
                .iter()
                .any(|file| others.contains(&plain_path(file)))
        }
        _ => false,
    }
}

/// The same file for `src/../a.ts` and `a.ts`: agents write both.
fn plain_path(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            component => plain.push(component),
        }
    }
    plain
}

pub(super) fn studio_name(studio: StudioKind) -> &'static str {
    match studio {
        StudioKind::Research => "Research",
        StudioKind::Plan => "Plan",
        StudioKind::SolutionDesign => "Solution Design",
        StudioKind::UiUxDesign => "UI/UX Design",
        StudioKind::Build => "Build",
        StudioKind::Test => "Test",
        StudioKind::Release => "Release",
    }
}

fn died_twice_sentence(provider: &str, agent: &str) -> String {
    format!(
        "{} stopped twice while {agent} was working.",
        cli_name(provider)
    )
}

/// The names in the sentences of the `E-…` table. An id that is not here is shown as it is.
fn cli_name(provider: &str) -> &str {
    match provider {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        other => other,
    }
}
