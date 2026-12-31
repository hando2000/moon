//! Opening, answering and withdrawing cards: the table `T-CA-*`.

use super::draft::{Draft, Handled};
use super::{Effect, Ignored};
use crate::config::{ModelTier, StepAction};
use crate::model::*;
use crate::outcome::Problem;

impl Draft<'_> {
    /// `T-CA-01`. The thread and the session wait for the person from here on.
    pub fn open_card(
        &mut self,
        thread: ThreadId,
        session: Option<SessionId>,
        body: CardBody,
    ) -> Handled {
        let state = if matches!(body, CardBody::Ready(_)) {
            ThreadState::Ready
        } else {
            ThreadState::NeedsYou
        };
        self.add_card(thread, Some(thread), session, body)?;
        self.wait_for_person(thread, state)
    }

    fn wait_for_person(&mut self, thread: ThreadId, state: ThreadState) -> Handled {
        if let Some(session) = self.board.live_session(thread).map(|session| session.id) {
            self.session_mut(session)?.state = SessionState::NeedsYou;
        }
        self.set_state(thread, state)
    }

    fn add_card(
        &mut self,
        about: ThreadId,
        thread: Option<ThreadId>,
        session: Option<SessionId>,
        body: CardBody,
    ) -> Handled {
        let id = CardId(self.new_id());
        let project = self.thread(about)?.project;
        self.board.cards.insert(
            id,
            Card {
                id,
                project,
                thread,
                session,
                state: CardState::Open,
                body,
                answer: None,
                opened_at: self.now,
                closed_at: None,
                withdrawn_because: None,
            },
        );
        self.effects.push(Effect::Notify(id));
        Ok(())
    }

    pub fn stop_with_card(
        &mut self,
        thread: ThreadId,
        error: ErrorCode,
        sentence: String,
        log_tail: String,
    ) -> Handled {
        let session = self.board.live_session(thread).map(|session| session.id);
        let body = CardBody::Stopped {
            error,
            sentence,
            log_tail,
        };
        self.open_card(thread, session, body)
    }

    /// The CLI itself is the problem, so every thread that uses it stops, with one card for all of
    /// them (`FR-CARD-11.AC2`). A signed-out CLI also stops the runs that have not noticed yet
    /// (`E-04`).
    pub fn stop_for_provider(
        &mut self,
        thread: ThreadId,
        error: ErrorCode,
        sentence: String,
    ) -> Handled {
        let project = self.thread(thread)?.project;
        let session = self.board.live_session(thread).map(|session| session.id);
        let provider = session
            .and_then(|session| self.board.stopped_provider(session))
            .map(str::to_owned);
        self.wait_for_person(thread, ThreadState::NeedsYou)?;
        let open = self.board.open_card(thread).cloned();
        let same = open.as_ref().is_some_and(
            |card| matches!(card.body, CardBody::Stopped { error: shown, .. } if shown == error),
        );
        if !same {
            // One shared card for each CLI. A sign-out concerns every thread of the CLI, so it
            // takes that place from a card about a limit.
            let mut owner = None;
            if let Some((card, session)) = open.and_then(|card| Some((card.id, card.session?))) {
                if error == ErrorCode::E04 {
                    let first = self.session(session)?.thread;
                    self.card_mut(card)?.thread = Some(first);
                } else {
                    owner = Some(thread);
                }
            }
            let body = CardBody::Stopped {
                error,
                sentence,
                log_tail: String::new(),
            };
            self.add_card(thread, owner, session, body)?;
        }
        if error != ErrorCode::E04 {
            return Ok(());
        }
        let others: Vec<_> = self
            .board
            .threads
            .values()
            .filter(|other| other.project == project && other.state == ThreadState::Working)
            .filter_map(|other| Some((other.id, self.board.live_session(other.id)?.id)))
            .filter(|(_, session)| {
                self.board.agent_runs.values().any(|run| {
                    run.is_live()
                        && Some(&run.provider) == provider.as_ref()
                        && self
                            .board
                            .step_runs
                            .get(&run.step_run)
                            .is_some_and(|step| step.session == *session)
                })
            })
            .collect();
        for (other, session) in others {
            let stopped = self.lose_runs(false, |row| row.id == session);
            self.stop_runs(stopped);
            self.wait_for_person(other, ThreadState::NeedsYou)?;
        }
        Ok(())
    }

    /// `T-CA-03`. Only the thread's own card: a shared one still counts for the others.
    pub fn withdraw_card(&mut self, thread: ThreadId, because: &str) {
        let now = self.now;
        for card in self.board.cards.values_mut() {
            if card.thread == Some(thread) && card.state == CardState::Open {
                card.state = CardState::Withdrawn;
                card.closed_at = Some(now);
                card.withdrawn_because = Some(because.into());
            }
        }
    }

    /// The agent that asked is dead, so there is nobody left to allow anything to.
    pub fn request_is_gone(&mut self, run: AgentRunId, thread: ThreadId) -> Handled {
        let asked = self.board.open_card(thread).is_some_and(
            |card| matches!(&card.body, CardBody::Allow(asked) if asked.agent_run == run),
        );
        if asked {
            self.withdraw_card(thread, "The agent stopped.");
            self.queue(thread)?;
        }
        Ok(())
    }

    /// A shared card moves to another waiting thread when the thread it began with goes away, and
    /// is withdrawn with the last one.
    pub fn tidy_shared_cards(&mut self) {
        let shared: Vec<_> = self
            .board
            .cards
            .values()
            .filter(|card| {
                card.state == CardState::Open && card.thread.is_none() && card.session.is_some()
            })
            .cloned()
            .collect();
        for card in shared {
            let sessions: Vec<_> = self
                .sharing(&card)
                .into_iter()
                .filter_map(|thread| Some(self.board.live_session(thread)?.id))
                .collect();
            let now = self.now;
            let Some(row) = self.board.cards.get_mut(&card.id) else {
                continue;
            };
            match sessions.first() {
                None => {
                    row.state = CardState::Withdrawn;
                    row.closed_at = Some(now);
                    row.withdrawn_because = Some("No thread waits for this any more.".into());
                }
                Some(_)
                    if card
                        .session
                        .is_some_and(|session| sessions.contains(&session)) => {}
                Some(first) => row.session = Some(*first),
            }
        }
    }

    fn sharing(&self, card: &Card) -> Vec<ThreadId> {
        self.board
            .threads
            .keys()
            .copied()
            .filter(|thread| self.board.shares_card(card, *thread))
            .collect()
    }

    pub fn agent_run_asks(&mut self, run: AgentRunId, card: AllowCard) -> Handled {
        let (session, thread) = self.thread_of(run)?;
        let row = self.agent_run(run)?;
        let current = self.step_run(row.step_run)?.state == StepState::Running;
        let fits = if card.after_the_fact {
            row.is_uncommitted()
        } else {
            row.is_live()
        };
        let state = &self.thread(thread)?.state;
        let active = matches!(
            state,
            ThreadState::Working | ThreadState::Waiting | ThreadState::NeedsYou
        );
        if !fits || !current || !active || card.agent_run != run {
            return Err(Ignored("the agent run cannot ask now"));
        }
        if !card.after_the_fact {
            self.agent_run_mut(run)?.state = AgentRunState::WaitingForPermission;
        }
        if self.board.open_card(thread).is_some() {
            return Ok(());
        }
        self.open_card(thread, Some(session), CardBody::Allow(card))
    }

    /// `T-CA-02`. Only an open card takes an answer, so a second press does nothing.
    pub fn answer_card(&mut self, id: CardId, answer: CardAnswer) -> Handled {
        let card = self.card(id)?.clone();
        if card.state != CardState::Open {
            return Err(Ignored("the card is already closed"));
        }
        let sharing = match card.thread {
            Some(_) => Vec::new(),
            None => self.sharing(&card),
        };
        let now = self.now;
        let row = self.card_mut(id)?;
        row.state = CardState::Answered;
        row.answer = Some(answer.clone());
        row.closed_at = Some(now);
        let Some(thread) = card.thread else {
            return self.answer_card_without_thread(card, answer, sharing);
        };
        match (card.body, answer) {
            (CardBody::Question { options, .. }, CardAnswer::Option { index })
                if index < options.len() =>
            {
                self.question_answered(thread)
            }
            (CardBody::Question { .. }, CardAnswer::Text { .. }) => self.question_answered(thread),
            (CardBody::Build { .. }, CardAnswer::Option { index: 0 })
            | (CardBody::Look { .. }, CardAnswer::Option { index: 0 }) => {
                let done = card
                    .session
                    .ok_or(Ignored("the card belongs to no session"))?;
                let studio = self.session(done)?.studio;
                self.set_state(thread, ThreadState::Waiting)?;
                self.open_next_session(thread, Some(studio))?;
                Ok(())
            }
            (CardBody::Build { .. }, CardAnswer::Option { index: 1 }) => {
                self.keep_for_later(thread, LaterReason::ResearchDone)
            }
            // `T-TH-09`. The engine checks the gate once more before it writes anything.
            (CardBody::Ready(_), CardAnswer::Merge) => {
                self.set_state(thread, ThreadState::Merging)?;
                self.push_merge(thread);
                Ok(())
            }
            (CardBody::Ready(_), CardAnswer::AskForChange { text, frame }) => {
                let row = self.thread(thread)?;
                let (project, left_out) = (row.project, row.left_out.clone());
                let route = [StudioKind::Build, StudioKind::Test, StudioKind::Release]
                    .into_iter()
                    .filter(|studio| !left_out.iter().any(|left| left.studio == *studio))
                    .collect();
                let message =
                    self.add_message(project, Some(thread), MessageFrom::Person, text.clone());
                self.request_change(thread, message, text, frame, route)
            }
            (CardBody::Stuck { times, .. }, CardAnswer::TryAgain { model }) => {
                self.unstick(thread, times == 0, model)
            }
            (
                CardBody::Stuck {
                    requirement: Some(requirement),
                    times: 1..,
                    ..
                },
                CardAnswer::LeaveOut,
            ) => {
                self.forget_count(thread)?;
                self.leave_out(thread, requirement)
            }
            (CardBody::Stuck { .. }, CardAnswer::Text { text }) => self.fix_as_told(thread, text),
            (
                CardBody::Limit {
                    provider, until, ..
                },
                CardAnswer::Wait,
            ) => {
                self.queue(thread)?;
                self.pause(&[thread], PauseReason::Limit { provider, until })
            }
            (CardBody::Limit { .. }, CardAnswer::TryAgain { model: None }) => self.queue(thread),
            (CardBody::Limit { provider, .. }, CardAnswer::Switch { to }) => {
                self.switch_provider(thread, &provider, &to)?;
                self.queue(thread)
            }
            (CardBody::Allow(asked), CardAnswer::Allow { always_in_project }) => {
                // A command made of several is asked about every time (`FR-CARD-09.AC4`).
                let always_in_project = always_in_project && !is_compound(&asked.what);
                self.permission_answered(thread, &asked, true, always_in_project)
            }
            (CardBody::Allow(asked), CardAnswer::DoNotAllow) => {
                self.permission_refused(id, thread, &asked)
            }
            (CardBody::Conflict { files, .. }, CardAnswer::Option { index: 0 }) => {
                let step = self.current_step_run(thread)?;
                self.send_back(step, conflict_problems(files, None))
            }
            (CardBody::Conflict { files, .. }, CardAnswer::Text { text }) => {
                let step = self.current_step_run(thread)?;
                self.send_back(step, conflict_problems(files, Some(text)))
            }
            // The person changed the code by hand, so nothing Release did before counts.
            (CardBody::Conflict { .. }, CardAnswer::TryAgain { model: None }) => {
                let session = self.live(thread)?;
                for step in 0..self.steps(session).len() {
                    self.restart_step(session, step)?;
                }
                self.queue(thread)
            }
            (CardBody::Stopped { error, .. }, answer) => {
                self.stop_answered(thread, card.session, error, answer)
            }
            _ => Err(NO_SUCH_ANSWER),
        }
    }

    fn answer_card_without_thread(
        &mut self,
        card: Card,
        answer: CardAnswer,
        sharing: Vec<ThreadId>,
    ) -> Handled {
        match (card.body, answer) {
            (CardBody::Project { .. }, CardAnswer::UseSetup { setup }) => {
                self.use_setup(card.project, setup)
            }
            (
                CardBody::Project {
                    missing_git: true, ..
                },
                CardAnswer::StartGit,
            ) => Ok(()),
            (CardBody::Stopped { .. }, CardAnswer::TryAgain { model: None }) => sharing
                .into_iter()
                .try_for_each(|thread| self.queue(thread)),
            (
                CardBody::Stopped { .. },
                CardAnswer::TryAgain { model: Some(to) } | CardAnswer::Switch { to },
            ) => {
                let provider = card
                    .session
                    .and_then(|session| self.board.stopped_provider(session))
                    .map(str::to_owned)
                    .unwrap_or_default();
                for thread in sharing {
                    self.switch_provider(thread, &provider, &to)?;
                    self.queue(thread)?;
                }
                Ok(())
            }
            _ => Err(NO_SUCH_ANSWER),
        }
    }

    fn use_setup(&mut self, project: ProjectId, setup: ProjectSetup) -> Handled {
        let now = self.now;
        self.project_mut(project)?.setup = ProjectSetup {
            approved_at: Some(now),
            ..setup
        };
        Ok(())
    }

    fn live(&self, thread: ThreadId) -> Result<SessionId, Ignored> {
        self.board
            .live_session(thread)
            .map(|session| session.id)
            .ok_or(Ignored("the thread has no session to go on with"))
    }

    fn current_step_run(&self, thread: ThreadId) -> Result<StepRunId, Ignored> {
        let session = self.live(thread)?;
        self.current_step(session)
            .and_then(|step| self.board.latest_step_run(session, step))
            .map(|step| step.id)
            .ok_or(Ignored("the session is at no step"))
    }

    /// `T-TH-07`, unless another agent of the step has a question too (`SBR-07`).
    fn question_answered(&mut self, thread: ThreadId) -> Handled {
        let step = self.current_step_run(thread)?;
        if self.ask_next_question(step)? {
            return Ok(());
        }
        self.queue(thread)
    }

    /// The agent is in the middle of something, so it goes on at once, even when that is one
    /// thread more than there are slots (`SBR-10`).
    fn permission_answered(
        &mut self,
        thread: ThreadId,
        asked: &AllowCard,
        allow: bool,
        always_in_project: bool,
    ) -> Handled {
        let session = self.live(thread)?;
        let run = self.agent_run_mut(asked.agent_run)?;
        if run.state == AgentRunState::WaitingForPermission {
            run.state = AgentRunState::Running;
        }
        self.effects.push(Effect::AnswerPermission {
            run: asked.agent_run,
            allow,
            always_in_project,
        });
        self.session_mut(session)?.state = SessionState::Running;
        self.set_state(thread, ThreadState::Working)?;
        // Other agents or a command of the step may have ended while the card was open.
        self.go_on(thread)
    }

    /// `FR-CARD-09.AC3`: asking twice for the same thing means the agent knows no other way.
    fn permission_refused(&mut self, card: CardId, thread: ThreadId, asked: &AllowCard) -> Handled {
        let refused_before = self.board.cards.values().any(|earlier| {
            earlier.id != card
                && earlier.answer == Some(CardAnswer::DoNotAllow)
                && matches!(&earlier.body, CardBody::Allow(other)
                    if other.agent_run == asked.agent_run && other.what == asked.what)
        });
        if !refused_before || asked.after_the_fact {
            return self.permission_answered(thread, asked, false, false);
        }
        let agent = self.agent_run(asked.agent_run)?.agent.clone();
        let stopped = self.lose_runs(false, |session| session.thread == thread);
        self.stop_runs(stopped);
        self.stop_with_card(
            thread,
            ErrorCode::E21,
            format!("{agent} cannot go on without this."),
            asked.what.clone(),
        )
    }

    fn stop_answered(
        &mut self,
        thread: ThreadId,
        about: Option<SessionId>,
        error: ErrorCode,
        answer: CardAnswer,
    ) -> Handled {
        let row = self.thread(thread)?;
        let installs = self.project(row.project)?.setup.install.is_some();
        let command_failed = error == ErrorCode::E15
            || (error == ErrorCode::Moon && row.worktree.is_none() && installs);
        match answer {
            CardAnswer::TryAgain { model: None } => {}
            CardAnswer::TryAgain { model: Some(to) } | CardAnswer::Switch { to } => {
                let session = self.live(thread)?;
                let provider = self
                    .board
                    .stopped_provider(session)
                    .ok_or(NO_SUCH_ANSWER)?
                    .to_owned();
                self.switch_provider(thread, &provider, &to)?;
            }
            // The next run asks again, and this time the person knows what for.
            CardAnswer::Allow { .. } if error == ErrorCode::E21 => {}
            CardAnswer::UseSetup { setup } if command_failed => {
                let project = self.thread(thread)?.project;
                self.use_setup(project, setup)?;
                // Without a worktree the thread is prepared again when it gets a slot.
                self.thread_mut(thread)?.worktree = None;
            }
            _ => return Err(NO_SUCH_ANSWER),
        }
        if error == ErrorCode::E17 {
            return self.start_over(thread);
        }
        // The merge gate missed results: Test runs again, and Release after it.
        if let Some(test) = about
            && self.session(test)?.state == SessionState::Done
        {
            for step in 0..self.steps(test).len() {
                self.restart_step(test, step)?;
            }
            self.reopen(test)?;
        }
        self.queue(thread)
    }

    /// `T-ST-06`.
    fn unstick(
        &mut self,
        thread: ThreadId,
        same_step: bool,
        model: Option<ModelChoice>,
    ) -> Handled {
        let step = self.stuck_step(thread).ok_or(Ignored("no step is stuck"))?;
        self.forget_count(thread)?;
        if same_step {
            let row = self.step_run(step)?;
            let (session, index) = (row.session, row.step);
            if row.command.is_some() {
                self.command_again(step)?;
            } else {
                self.restart_step(session, index)?;
            }
            return self.queue(thread);
        }
        if let Some(model) = model {
            let (session, index) = self.repaired_by(step)?;
            if let StepAction::Agents { agent, .. } = self.step_setup(session, index).action {
                self.set_model(session, &model, |resolved| resolved.setup.name == agent)?;
            }
        }
        let problems = self.step_run(step)?.problems.clone();
        self.send_back_stuck(step, problems)
    }

    /// `FR-CARD-07.AC4`: the person's own words go to the step that repairs.
    pub fn fix_as_told(&mut self, thread: ThreadId, words: String) -> Handled {
        let step = self.stuck_step(thread).ok_or(Ignored("no step is stuck"))?;
        self.forget_count(thread)?;
        let mut problems = vec![Problem {
            place: "You".into(),
            sentence: words,
            requirement: None,
        }];
        problems.extend(self.step_run(step)?.problems.clone());
        self.send_back_stuck(step, problems)
    }

    /// The row keeps saying that the step got stuck.
    fn send_back_stuck(&mut self, step: StepRunId, problems: Vec<Problem>) -> Handled {
        self.send_back(step, problems)?;
        self.step_run_mut(step)?.state = StepState::Stuck;
        Ok(())
    }

    /// `SBR-08`: an answer of the person gives the check all its tries again.
    fn forget_count(&mut self, thread: ThreadId) -> Handled {
        let step = self.stuck_step(thread).ok_or(Ignored("no step is stuck"))?;
        self.step_run_mut(step)?.times_sent_back = 0;
        Ok(())
    }

    /// The one exception to `SBR-12`: the person chose another model for this session.
    fn set_model(
        &mut self,
        session: SessionId,
        to: &ModelChoice,
        which: impl Fn(&crate::config::ResolvedAgent) -> bool,
    ) -> Handled {
        for agent in self
            .session_mut(session)?
            .setup
            .iter_mut()
            .flat_map(|setup| &mut setup.agents)
        {
            if which(agent) {
                agent.chosen = to.clone();
                agent.instead_because = Some("You chose this model.".into());
            }
        }
        // Runs that still wait for a place were given their model when they were queued.
        let board = &mut self.board;
        let setup = board
            .sessions
            .get(&session)
            .and_then(|row| row.setup.as_ref());
        let agents = setup.map_or(&[][..], |setup| &setup.agents);
        for run in board.agent_runs.values_mut() {
            let step = board.step_runs.get(&run.step_run);
            let ours = step.is_some_and(|step| step.session == session);
            let agent = agents.iter().find(|agent| agent.setup.name == run.agent);
            if let (true, AgentRunState::Queued, Some(agent)) = (ours, run.state, agent) {
                run.provider = agent.chosen.provider.clone();
                run.model = agent.chosen.model.clone();
            }
        }
        Ok(())
    }

    fn switch_provider(&mut self, thread: ThreadId, from: &str, to: &ModelChoice) -> Handled {
        let session = self.live(thread)?;
        self.set_model(session, to, |agent| agent.chosen.provider == from)
    }

    /// The model of a stronger agent in the same session: Moon knows that one can run here
    /// (`FR-CARD-07.AC2`).
    pub fn stronger_model(&self, step_run: StepRunId) -> Result<Option<ModelChoice>, Ignored> {
        let (session, step) = self.repaired_by(step_run)?;
        let StepAction::Agents { agent: name, .. } = self.step_setup(session, step).action else {
            return Ok(None);
        };
        let Some(setup) = &self.session(session)?.setup else {
            return Ok(None);
        };
        let Some(agent) = setup.agents.iter().find(|agent| agent.setup.name == name) else {
            return Ok(None);
        };
        Ok(setup
            .agents
            .iter()
            .filter(|other| {
                strength(other.setup.tier) > strength(agent.setup.tier)
                    && other.chosen != agent.chosen
            })
            .max_by_key(|other| strength(other.setup.tier))
            .map(|other| other.chosen.clone()))
    }
}

const NO_SUCH_ANSWER: Ignored = Ignored("this card has no such answer");

fn strength(tier: ModelTier) -> u8 {
    match tier {
        ModelTier::Light => 0,
        ModelTier::Medium => 1,
        ModelTier::Strong => 2,
    }
}

fn is_compound(command: &str) -> bool {
    ["&", ";", "|", "\n", "`", "$("]
        .iter()
        .any(|separator| command.contains(separator))
}

fn conflict_problems(files: Vec<std::path::PathBuf>, words: Option<String>) -> Vec<Problem> {
    let told = words.map(|sentence| Problem {
        place: "You".into(),
        sentence,
        requirement: None,
    });
    let files = files.into_iter().map(|file| Problem {
        place: file.to_string_lossy().into_owned(),
        sentence: "This thread and main changed the same lines. Keep what both of them need."
            .into(),
        requirement: None,
    });
    told.into_iter().chain(files).collect()
}
