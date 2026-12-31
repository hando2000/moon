//! Every row of the four transition tables, the rules and errors the machine is responsible for,
//! and random events that look for a broken rule. `Moon` plays the engine: it carries out effects,
//! and each one ends well unless a test wrote another ending into the script.

use std::path::PathBuf;

use rand::{Rng as _, SeedableRng as _, rngs::StdRng, seq::IndexedRandom as _};
use studio_core::{board::*, config::*, machine::*, model::*, outcome::*, policy::*};
use {
    AgentRunState as Run, CardAnswer as Answer, SessionState as Se, StepState as St, StudioKind::*,
    ThreadState as Th,
};

const PROJECT: ProjectId = ProjectId(1);
const MESSAGE: MessageId = MessageId(2);
const WORDS: &str = "the total for january is wrong!!";
const SHORT: [StudioKind; 3] = [Build, Test, Release];
const ALL: [StudioKind; 7] = [
    Research,
    Plan,
    SolutionDesign,
    UiUxDesign,
    Build,
    Test,
    Release,
];

struct Ids(i64);

impl NewIds for Ids {
    fn next(&mut self) -> i64 {
        self.0 += 1;
        self.0
    }
}

struct Moon {
    board: Board,
    ids: Ids,
    now: Millis,
    limits: Limits,
    /// What the engine still has to finish.
    pending: Vec<Effect>,
    /// Of the last event.
    effects: Vec<Effect>,
    changes: Vec<Change>,
    /// What ends differently, by the name of the step or the command, used once and in order.
    script: Vec<(String, Ending)>,
    /// What ran, by the same names.
    log: Vec<String>,
    events: Vec<Event>,
    /// Requests that came while another card was open.
    held: Vec<AllowCard>,
    /// What the person changed in the setup that Moon ships with.
    edit: fn(&mut SessionSetup),
}

#[derive(Clone)]
enum Ending {
    Agent(RunEnd),
    Exit(Option<i32>),
    Update(UpdateResult),
    Gate(Vec<GateBlock>),
    Merge(MergeResult),
}
use Ending::{Agent, Exit, Gate};

fn command(command: &str) -> Option<ProjectCommand> {
    Some(ProjectCommand {
        command: command.into(),
        fingerprint: String::new(),
    })
}

fn model(provider: &str, model: &str) -> ModelChoice {
    ModelChoice {
        provider: provider.into(),
        model: model.into(),
    }
}

fn agents(name: &str, agent: &str, copies: u8, does: AgentWork, back: Option<&str>) -> StepSetup {
    StepSetup {
        name: name.into(),
        action: StepAction::Agents {
            agent: agent.into(),
            copies,
            instruction: String::new(),
            does,
        },
        check: back.map(|name| CheckSetup {
            sends_back_to: match name {
                "" => SendBackTo::StudioBefore,
                name => SendBackTo::Step { name: name.into() },
            },
            at_most: 2,
        }),
        run_project_tests: false,
    }
}

fn moon_does(name: &str, task: MoonTask) -> StepSetup {
    StepSetup {
        name: name.into(),
        action: StepAction::Moon {
            task,
            agent: "QA".into(),
            instruction: String::new(),
        },
        check: None,
        run_project_tests: true,
    }
}

/// The steps that Moon ships with.
fn setup(kind: StudioKind) -> SessionSetup {
    use AgentWork::*;
    let (draft, check, author) = match kind {
        Plan => (
            "Write requirements",
            "Check requirements",
            "Product Manager",
        ),
        SolutionDesign => ("Choose the approach", "Check the approach", "Architect"),
        _ => ("Draw the screens", "Check the screens", "Designer"),
    };
    let steps = match kind {
        Research => vec![
            agents("Compare what exists", "Researcher", 2, ReviewOnly, None),
            agents(
                "Write the findings",
                "Product Manager",
                1,
                WriteDocument,
                None,
            ),
        ],
        Plan | SolutionDesign | UiUxDesign => vec![
            agents(draft, author, 1, WriteDocument, None),
            agents(check, "Reviewer", 1, ReviewOnly, Some(draft)),
        ],
        Build => vec![
            agents("Split into tasks", "Architect", 1, SplitTasks, None),
            agents("Write the code", "Developer", 3, WriteCode, None),
            agents(
                "Review the code",
                "Reviewer",
                1,
                ReviewOnly,
                Some("Write the code"),
            ),
        ],
        Test => vec![
            moon_does("Run all tests", MoonTask::RunTests),
            agents("Check every requirement", "QA", 1, UseApp, Some("")),
        ],
        Release => vec![
            moon_does("Update from main", MoonTask::UpdateFromBase),
            agents("Record the feature", "QA", 1, RecordApp, None),
            agents(
                "Write the release note",
                "Release Manager",
                1,
                WriteDocument,
                None,
            ),
        ],
    };
    let resolved = |name: &str| {
        let (tier, chosen) = match name {
            "Architect" => (ModelTier::Strong, model("claude-code", "opus")),
            "Reviewer" | "QA" => (ModelTier::Medium, model("codex", "gpt")),
            _ => (ModelTier::Medium, model("claude-code", "sonnet")),
        };
        ResolvedAgent {
            setup: AgentSetup {
                name: name.into(),
                tier,
                models: vec![chosen.clone()],
                role: String::new(),
                rules: Vec::new(),
                skills: Vec::new(),
            },
            chosen,
            instead_because: None,
            skills: Vec::new(),
        }
    };
    let names = steps.iter().filter_map(|step| match &step.action {
        StepAction::Agents { agent, .. } => Some(resolved(agent)),
        StepAction::Moon { .. } => None,
    });
    SessionSetup {
        agents: names.collect(),
        studio: StudioSetup {
            kind,
            purpose: String::new(),
            when_to_use: String::new(),
            rules: Vec::new(),
            steps,
            when_finished: match kind {
                Research => WhenFinished::AskIfBuilt,
                Release => WhenFinished::PersonMerges,
                _ => WhenFinished::GoOn,
            },
        },
        project_rules: Vec::new(),
    }
}

fn outcome(result: OutcomeResult) -> Ending {
    Agent(RunEnd::Outcome(Outcome {
        result,
        summary: "All good.".into(),
        files: Vec::new(),
    }))
}

fn done(tasks: &[(&str, &str)], checks: &[(i64, RequirementResult)]) -> Ending {
    outcome(OutcomeResult::Done {
        document: None,
        requirements: Vec::new(),
        tasks: tasks
            .iter()
            .map(|(title, file)| TaskAssignment {
                title: (*title).into(),
                files: vec![file.into()],
            })
            .collect(),
        checks: checked(checks),
    })
}

fn checked(checks: &[(i64, RequirementResult)]) -> Vec<CheckedRequirement> {
    let check = |(requirement, result): &(i64, RequirementResult)| CheckedRequirement {
        requirement: *requirement,
        result: *result,
        sentence: format!("R{requirement} needs a phone."),
        evidence: vec!["january.png".into()],
    };
    checks.iter().map(check).collect()
}

fn not_passed(sentence: &str) -> Ending {
    all_wrong(&[(sentence, Some(1))])
}

fn all_wrong(problems: &[(&str, Option<i64>)]) -> Ending {
    let problem = |(sentence, requirement): &(&str, Option<i64>)| Problem {
        place: "src/totals.ts:41".into(),
        sentence: (*sentence).into(),
        requirement: *requirement,
    };
    outcome(OutcomeResult::NotPassed {
        problems: problems.iter().map(problem).collect(),
        checks: checked(&[(1, RequirementResult::Failed)]),
    })
}

fn question(question: &str) -> Ending {
    let option = |label: &str| CardOption {
        label: label.into(),
        consequence: String::new(),
        recommended: label == "Yes",
    };
    outcome(OutcomeResult::Question {
        question: question.into(),
        options: vec![option("Yes"), option("No")],
    })
}

fn crashed() -> Ending {
    Agent(RunEnd::Crashed {
        exit_code: Some(1),
        stderr_tail: "segfault".into(),
    })
}

fn try_again() -> Answer {
    Answer::TryAgain { model: None }
}

fn text(text: &str) -> Answer {
    Answer::Text { text: text.into() }
}

fn option(index: usize) -> Answer {
    Answer::Option { index }
}

fn allow(always_in_project: bool) -> Answer {
    Answer::Allow { always_in_project }
}

fn change(text: &str) -> Answer {
    Answer::AskForChange {
        text: text.into(),
        frame: None,
    }
}

fn switch() -> Answer {
    Answer::Switch {
        to: model("codex", "gpt"),
    }
}

fn with_opus() -> Answer {
    Answer::TryAgain {
        model: Some(model("claude-code", "opus")),
    }
}

fn permission(run: AgentRunId, allow: bool, always_in_project: bool) -> Effect {
    Effect::AnswerPermission {
        run,
        allow,
        always_in_project,
    }
}

fn clean_up(thread: ThreadId, drop_branch: bool) -> Effect {
    Effect::CleanUp {
        thread,
        drop_branch,
    }
}

fn limit(until: Millis) -> PauseReason {
    PauseReason::Limit {
        provider: "codex".into(),
        until: Some(until),
    }
}

fn base_moved() -> Event {
    Event::BaseMoved {
        project: PROJECT,
        to: "main2".into(),
    }
}

fn worktree_failed(thread: ThreadId, error: ErrorCode, log_tail: &str) -> Event {
    Event::WorktreeFailed {
        thread,
        error,
        log_tail: log_tail.into(),
    }
}

fn words_added(thread: ThreadId, words: &str) -> Event {
    Event::WordsAdded {
        thread,
        message: MESSAGE,
        words: words.into(),
    }
}

fn change_requested(thread: ThreadId, words: &str, route: &[StudioKind]) -> Event {
    Event::ChangeRequested {
        thread,
        message: MESSAGE,
        words: words.into(),
        frame: None,
        route: route.to_vec(),
    }
}

impl Moon {
    fn new() -> Self {
        let mut board = Board::default();
        board.projects.insert(
            PROJECT,
            Project {
                id: PROJECT,
                root: "/app".into(),
                app_dir: PathBuf::new(),
                next_thread_number: 1,
                next_requirement_number: 1,
                setup: ProjectSetup {
                    install: command("npm ci"),
                    test: command("npm test"),
                    start: command("npm start"),
                    after_merge: command("npm run deploy"),
                    approved_at: Some(0),
                    ..Default::default()
                },
            },
        );
        Self {
            board,
            ids: Ids(100),
            now: 1_000,
            limits: Limits {
                threads_at_once: 2,
                agent_places: 3,
            },
            pending: Vec::new(),
            effects: Vec::new(),
            changes: Vec::new(),
            script: Vec::new(),
            log: Vec::new(),
            events: Vec::new(),
            held: Vec::new(),
            edit: |_| {},
        }
    }

    /// One thread with one requirement.
    fn with_thread(route: &[StudioKind]) -> (Self, ThreadId) {
        let mut moon = Self::new();
        let thread = moon.create("Fix the January total", route);
        moon.add_requirement(thread, 1);
        (moon, thread)
    }

    fn request(name: &str, route: &[StudioKind], later: bool) -> Event {
        Event::ThreadRequested {
            project: PROJECT,
            message: MESSAGE,
            name: name.into(),
            words: WORDS.into(),
            route: route.to_vec(),
            reason: "It is a small fix.".into(),
            left_out: Vec::new(),
            later,
        }
    }

    fn create(&mut self, name: &str, route: &[StudioKind]) -> ThreadId {
        self.ok(Self::request(name, route, false));
        *self.board.threads.keys().next_back().unwrap()
    }

    fn add_requirement(&mut self, thread: ThreadId, number: i64) {
        let row = Requirement {
            id: RequirementId(self.ids.next()),
            thread,
            thread_version: 1,
            number,
            sentence: format!("Requirement {number}"),
            check: String::new(),
            result: RequirementResult::NotRun,
            evidence: Vec::new(),
        };
        self.board.apply(Change::Requirement(row));
    }

    // ----- What the engine does -----

    fn ok(&mut self, event: Event) {
        if let Err(ignored) = self.send(event.clone()) {
            panic!("{ignored:?}: {event:?}\n{:#?}", self.board.threads);
        }
    }

    fn send(&mut self, event: Event) -> Result<(), Ignored> {
        self.now += 1;
        let event_copy = event.clone();
        let transition = handle(&self.board, event, self.limits, self.now, &mut self.ids)?;
        let before = (self.working(), self.board.agents_running());
        self.take(transition);
        if let Event::AgentRunAsks { card, .. } = &event_copy {
            let shown = CardBody::Allow(card.clone());
            let mut cards = self.board.cards.values();
            if !cards.any(|card| card.state == CardState::Open && card.body == shown) {
                self.held.push(card.clone());
            }
        }
        self.events.push(event_copy);
        self.check(before);
        Ok(())
    }

    fn take(&mut self, transition: Transition) {
        for change in &transition.changes {
            self.board.apply(change.clone());
        }
        for effect in &transition.effects {
            match effect {
                Effect::StopAgentRuns(runs) => self.pending.retain(
                    |effect| !matches!(effect, Effect::StartAgentRun(run) if runs.contains(run)),
                ),
                Effect::PrepareWorktree(_)
                | Effect::RebuildWorktree(_)
                | Effect::StartAgentRun(_)
                | Effect::CommitWork(_)
                | Effect::RunProjectTests(_)
                | Effect::UpdateFromBase(_)
                | Effect::CheckGate(_)
                | Effect::Merge { .. }
                    if !self.pending.contains(effect) =>
                {
                    self.pending.push(effect.clone())
                }
                _ => {}
            }
        }
        self.changes = transition.changes;
        self.effects = transition.effects;
    }

    /// Moon is killed and opened again.
    fn restart(&mut self) {
        let transition = recover(&self.board, self.now, &mut self.ids);
        self.pending.clear();
        self.held.clear();
        self.take(transition);
    }

    fn give_slots(&mut self) {
        for thread in next_threads(&self.board, self.limits) {
            let fresh = self.session(thread, Se::Waiting).cloned();
            if let Some(mut session) = fresh.filter(|session| session.setup.is_none()) {
                let mut copy = setup(session.studio);
                (self.edit)(&mut copy);
                session.setup = Some(copy);
                self.board.apply(Change::Session(session));
            }
            self.ok(Event::Start(thread));
        }
    }

    /// The thread, the name in the log and in scripts, and whether anybody still waits for it.
    fn about(&self, effect: &Effect) -> Option<(ThreadId, String, bool)> {
        let works = |thread: &ThreadId| self.board.threads[thread].state == Th::Working;
        let of_step = |step: &StepRunId| {
            let row = self.board.step_runs.get(step)?;
            let session = self.board.sessions.get(&row.session)?;
            let steps = &session.setup.as_ref()?.studio.steps;
            let name = steps.get(row.step).map_or("", |step| step.name.as_str());
            let runs = row.state == St::Running && session.state == Se::Running;
            let runs = runs && works(&session.thread);
            Some((session.thread, name.to_owned(), runs))
        };
        let run = |run| self.board.agent_runs.get(run);
        Some(match effect {
            Effect::PrepareWorktree(id) | Effect::RebuildWorktree(id) => {
                let missing = self.board.threads.get(id)?.worktree.is_none() && works(id);
                (*id, "prepare".into(), missing)
            }
            Effect::StartAgentRun(id) => {
                let (thread, name, _) = of_step(&run(id)?.step_run)?;
                (thread, name, run(id)?.state == Run::Running)
            }
            Effect::CommitWork(id) => {
                let (thread, ..) = of_step(&run(id)?.step_run)?;
                let asks = self.board.open_card(thread).is_some_and(
                    |card| matches!(&card.body, CardBody::Allow(asked) if asked.agent_run == *id),
                );
                let asks = asks || self.held.iter().any(|asked| asked.agent_run == *id);
                let waits = run(id)?.ended_at.is_none() && !asks;
                (thread, "commit".into(), waits)
            }
            Effect::RunProjectTests(step) => {
                let (thread, _, runs) = of_step(step)?;
                (thread, "tests".into(), runs)
            }
            Effect::UpdateFromBase(step) => {
                let (thread, _, runs) = of_step(step)?;
                (thread, "update".into(), runs)
            }
            Effect::CheckGate(id) => {
                self.board.threads.get(id)?;
                let ran = self.session(*id, Se::Running).is_none();
                (*id, "gate".into(), works(id) && ran)
            }
            Effect::Merge { thread, .. } => {
                (*thread, "merge".into(), self.state(*thread) == &Th::Merging)
            }
            _ => return None,
        })
    }

    fn end(&mut self, effect: Effect) -> Result<(), Ignored> {
        let Some((thread, name, _)) = self.about(&effect) else {
            return Ok(());
        };
        let written = self.script.iter().position(|(step, _)| *step == name);
        let ending = written.map(|index| self.script.remove(index).1);
        if name != "commit" {
            self.log.push(name.clone());
        }
        let commit = format!("c{}", self.ids.next());
        self.send(match (effect, ending) {
            (Effect::PrepareWorktree(_) | Effect::RebuildWorktree(_), _) => Event::WorktreeReady {
                thread,
                path: format!("/worktrees/{}", thread.0).into(),
                branch: format!("moon/{}", thread.0),
                base: "base".into(),
            },
            (Effect::StartAgentRun(run), ending) => {
                let open = |row: &&Requirement| {
                    row.thread == thread && row.result != RequirementResult::LeftOut
                };
                let requirements = self.board.requirements.values().filter(open);
                let passed: Vec<_> = match name.as_str() {
                    "Check every requirement" => requirements
                        .map(|row| (row.number, RequirementResult::Passed))
                        .collect(),
                    _ => Vec::new(),
                };
                let tasks: &[_] = match name.as_str() {
                    "Split into tasks" => &[("Fix it", "src/totals.ts")],
                    _ => &[],
                };
                let Agent(end) = ending.unwrap_or_else(|| done(tasks, &passed)) else {
                    panic!("{name} is a step of an agent");
                };
                ended(run, end)
            }
            (Effect::CommitWork(run), Some(Exit(code))) => {
                let step = self.board.agent_runs[&run].step_run;
                self.command_ended(step, "pre-commit", code)
            }
            (Effect::CommitWork(run), _) => Event::WorkCommitted {
                run,
                commit: Some(commit),
            },
            (Effect::RunProjectTests(step), ending) => {
                let code = match ending {
                    Some(Exit(code)) => code,
                    _ => Some(0),
                };
                self.command_ended(step, "npm test", code)
            }
            (Effect::UpdateFromBase(step), ending) => Event::BranchUpdated {
                step,
                result: match ending {
                    Some(Ending::Update(result)) => result,
                    _ => UpdateResult::Merged { commit },
                },
            },
            (Effect::CheckGate(_), ending) => Event::GateChecked {
                thread,
                blocks: match ending {
                    Some(Gate(blocks)) => blocks,
                    _ => Vec::new(),
                },
                card: ready_card(),
            },
            (_, Some(Ending::Merge(result))) => Event::MergeEnded { thread, result },
            _ => Event::MergeEnded {
                thread,
                result: MergeResult::Merged { commit },
            },
        })
    }

    fn command_ended(&self, step: StepRunId, command: &str, exit_code: Option<i32>) -> Event {
        Event::CommandEnded {
            step,
            result: CommandResult {
                command: command.into(),
                commit: "head".into(),
                exit_code,
                output_tail: "1 failed".into(),
                duration_ms: 1,
            },
        }
    }

    /// Once no card is open, the gate asks again for what it still holds.
    fn ask_again(&mut self) {
        for card in std::mem::take(&mut self.held) {
            let run = Effect::StartAgentRun(card.agent_run);
            match self.about(&run) {
                Some((thread, ..)) if self.state(thread) != &Th::Working => self.held.push(card),
                // Ignored when the agent is gone.
                _ => drop(self.send(asks(card.agent_run, &card.what, card.after_the_fact))),
            }
        }
    }

    /// The effect that ends next. Nobody is asked to do what no one waits for any more.
    fn next(&mut self) -> Option<Effect> {
        self.give_slots();
        self.ask_again();
        let waits = |effect: &Effect| self.about(effect).is_some_and(|(.., waits)| waits);
        let index = self.pending.iter().position(waits)?;
        Some(self.pending.remove(index))
    }

    fn play(&mut self) {
        while let Some(effect) = self.next() {
            self.end(effect).unwrap();
        }
    }

    /// Plays until the next thing to end is `name`, and returns it.
    fn until(&mut self, name: &str) -> Effect {
        while let Some(effect) = self.next() {
            if self.about(&effect).is_some_and(|(_, step, _)| step == name) {
                self.pending.insert(0, effect.clone());
                return effect;
            }
            self.end(effect).unwrap();
        }
        panic!("{name} never ran\n{:#?}", self.board.threads);
    }

    fn play_one(&mut self) {
        let effect = self.next().unwrap();
        self.end(effect).unwrap();
    }

    fn write(&mut self, script: Vec<(&str, Ending)>) {
        let entries = script.into_iter();
        self.script = entries
            .map(|(name, ending)| (name.to_owned(), ending))
            .collect();
    }

    /// The usual route, played to its end or to the first card.
    fn played_with(script: Vec<(&str, Ending)>) -> (Self, ThreadId) {
        let (mut moon, thread) = Self::with_thread(&SHORT);
        moon.write(script);
        moon.play();
        (moon, thread)
    }

    fn finishes(&mut self, thread: ThreadId) {
        self.play();
        assert_eq!(self.state(thread), &Th::Ready);
    }

    fn agent(&mut self, step: &str) -> AgentRunId {
        let Effect::StartAgentRun(run) = self.until(step) else {
            panic!("{step} is not a step of an agent");
        };
        run
    }

    // ----- What the person does and sees -----

    fn card(&self, thread: ThreadId) -> &Card {
        self.board.open_card(thread).unwrap()
    }

    fn answer(&mut self, thread: ThreadId, answer: Answer) {
        let card = self.card(thread).id;
        self.ok(Event::CardAnswered { card, answer });
    }

    fn refuses(&mut self, thread: ThreadId, answers: &[Answer]) {
        let card = self.card(thread).id;
        for answer in answers.iter().cloned() {
            let event = Event::CardAnswered { card, answer };
            assert!(self.send(event.clone()).is_err(), "{event:?}");
        }
    }

    fn pause(&mut self, thread: ThreadId) {
        self.ok(Event::Pause(vec![thread], PauseReason::ByPerson));
    }

    fn resume(&mut self, thread: ThreadId) {
        self.ok(Event::Resume(vec![thread]));
    }

    /// What an agent was told to repair.
    fn problem(&self, run: AgentRunId, index: usize) -> &Problem {
        &self.board.step_runs[&self.board.agent_runs[&run].step_run].problems[index]
    }

    fn question(&self, thread: ThreadId) -> &str {
        match &self.card(thread).body {
            CardBody::Question { question, .. } => question,
            other => panic!("{other:?}"),
        }
    }

    fn stopped(&self, thread: ThreadId) -> (ErrorCode, &str, &str) {
        match &self.card(thread).body {
            CardBody::Stopped {
                error,
                sentence,
                log_tail,
            } => (*error, sentence, log_tail),
            other => panic!("{other:?}"),
        }
    }

    fn stuck(&self, thread: ThreadId) -> (i64, &str, Option<RequirementId>) {
        match &self.card(thread).body {
            CardBody::Stuck {
                times,
                problem,
                requirement,
                ..
            } => (*times, problem, *requirement),
            other => panic!("{other:?}"),
        }
    }

    /// The message these exact words came with, when the last event kept them.
    fn kept(&self, thread: ThreadId, text: &str) -> Option<MessageId> {
        self.changes.iter().find_map(|change| match change {
            Change::ThreadWords(words) if words.thread == thread && words.text == text => {
                Some(words.message).filter(|_| words.version == 1)
            }
            _ => None,
        })
    }

    fn state(&self, thread: ThreadId) -> &Th {
        &self.board.threads[&thread].state
    }

    fn session(&self, thread: ThreadId, state: SessionState) -> Option<&Session> {
        let mut sessions = self.board.sessions.values();
        sessions.rfind(|session| session.thread == thread && session.state == state)
    }

    fn sessions(&self, thread: ThreadId) -> Vec<(StudioKind, SessionState)> {
        let sessions = self.board.sessions.values();
        sessions
            .filter(|session| session.thread == thread)
            .map(|session| (session.studio, session.state))
            .collect()
    }

    #[track_caller]
    fn assert_sessions(&self, thread: ThreadId, expected: &[(StudioKind, SessionState)]) {
        assert_eq!(self.sessions(thread), expected);
    }

    /// The runs of the steps of the last session of `studio`.
    fn steps(&self, studio: StudioKind) -> Vec<&StepRun> {
        let sessions = self.board.sessions.values();
        let mut sessions = sessions.filter(|row| row.studio == studio);
        let session = sessions.next_back().unwrap();
        let steps = self.board.step_runs.values();
        steps.filter(|step| step.session == session.id).collect()
    }

    fn last_step(&self, studio: StudioKind, index: usize) -> &StepRun {
        let mut steps = self.steps(studio).into_iter();
        steps.rfind(|step| step.step == index).unwrap()
    }

    fn played(&mut self) -> String {
        std::mem::take(&mut self.log).join(", ")
    }

    #[track_caller]
    fn assert_played(&mut self, expected: &str) {
        assert_eq!(self.played(), expected);
    }

    // ----- The rules that always hold -----

    fn working(&self) -> usize {
        let threads = self.board.threads.values();
        threads.filter(|thread| thread.state == Th::Working).count()
    }

    fn check(&self, (working, running): (usize, usize)) {
        let board = &self.board;
        let event = self.events.last();
        let why = || format!("after {:?}\n{board:?}", self.events);
        for thread in board.threads.values() {
            let cards = board
                .cards
                .values()
                .filter(|card| card.thread == Some(thread.id) && card.state == CardState::Open);
            let own_cards = cards.count();
            let running = self
                .sessions(thread.id)
                .iter()
                .filter(|(_, state)| *state == Se::Running)
                .count();
            assert!(own_cards <= 1 && running <= 1, "SBR-07 {}", why());
            let waits = matches!(thread.state, Th::NeedsYou | Th::Ready);
            let has_card = board.open_card(thread.id).is_some();
            assert_eq!(waits, has_card, "SBR-17 {}", why());
            let started = |effect: &Effect| matches!(effect, Effect::StartAgentRun(run) if self.about(effect).unwrap().0 == thread.id);
            let nowhere = thread.worktree.is_none() && self.effects.iter().any(started);
            assert!(!nowhere, "an agent without a folder {}", why());
            if thread.state == Th::Working {
                assert!(
                    self.is_busy(thread.id),
                    "nothing runs {thread:?} {:?} {:?} {}",
                    self.pending,
                    self.limits,
                    why()
                );
            }
        }
        for run in board.agent_runs.values() {
            let step = &board.step_runs[&run.step_run];
            let session = &board.sessions[&step.session];
            let state = &board.threads[&session.thread].state;
            let stopped = !matches!(state, Th::Working | Th::Waiting | Th::NeedsYou);
            let lives = matches!(run.state, Run::Running | Run::WaitingForPermission);
            assert!(
                !(stopped && lives),
                "an agent outlives its thread {}",
                why()
            );
            if run.state == Run::Queued {
                let over = matches!(step.state, St::Done | St::SentBack);
                assert!(!over, "a waiting task was dropped {}", why());
                let mut agents = session.setup.iter().flat_map(|setup| &setup.agents);
                let agent = agents.find(|agent| agent.setup.name == run.agent).unwrap();
                assert_eq!(agent.chosen, model(&run.provider, &run.model), "{}", why());
            }
            let result = run.outcome.as_ref().map(|outcome| &outcome.result);
            if let (
                Some(OutcomeResult::Question {
                    question: asked, ..
                }),
                St::Done,
            ) = (result, step.state)
            {
                let shown = |card: &Card| matches!(&card.body, CardBody::Question { question, .. } if question == asked);
                assert!(board.cards.values().any(shown), "never asked {}", why());
            }
        }
        let answer = event.and_then(|event| match event {
            Event::CardAnswered { answer, .. } => Some(answer),
            _ => None,
        });
        let allowed = matches!(answer, Some(Answer::Allow { .. } | Answer::DoNotAllow));
        let slots = self.limits.threads_at_once.max(working);
        assert!(allowed || self.working() <= slots, "SBR-10 {}", why());
        let places = self.limits.agent_places.max(running);
        assert!(board.agents_running() <= places, "SBR-11 {}", why());
        let merges = |effect: &Effect| matches!(effect, Effect::Merge { .. });
        let pressed = answer == Some(&Answer::Merge);
        assert!(
            pressed || !self.effects.iter().any(merges),
            "SBR-02 {}",
            why()
        );
        let mut once = board.clone();
        let first = recover(board, self.now, &mut Ids(self.ids.0));
        for change in first.changes {
            once.apply(change);
        }
        let second = recover(&once, self.now, &mut Ids(self.ids.0));
        assert_eq!(second.changes, [], "recovering twice {}", why());
        assert_eq!(second.effects, first.effects, "recovering twice {}", why());
    }

    /// Something will end, or an agent waits for a free place.
    fn is_busy(&self, thread: ThreadId) -> bool {
        let ends = self.pending.iter().any(|effect| {
            self.about(effect).is_some_and(|(about, _, waits)| {
                let asks = matches!(effect, Effect::StartAgentRun(run) if self.board.agent_runs[run].state == Run::WaitingForPermission) || self.held.iter().any(|asked| *effect == Effect::CommitWork(asked.agent_run));
                about == thread && (waits || asks)
            })
        });
        let queued = self.board.agent_runs.values().any(|run| {
            let session = self.board.step_runs[&run.step_run].session;
            run.state == Run::Queued && self.board.sessions[&session].thread == thread
        });
        ends || (queued && self.board.agents_running() >= self.limits.agent_places)
    }
}

fn ended(run: AgentRunId, end: RunEnd) -> Event {
    Event::AgentRunEnded {
        run,
        end,
        tokens_in: Some(10),
        tokens_out: Some(1),
    }
}

fn ready_card() -> ReadyCard {
    ReadyCard {
        commit: "head".into(),
        base: "main1".into(),
        files_changed: 1,
        requirements_passed: 1,
        requirements_total: 1,
        older_checks_passed: 0,
        recording: None,
        warnings: Vec::new(),
        merge_problem: None,
    }
}

// ----- Random events -----

fn pick<T: Clone>(random: &mut StdRng, from: &[T]) -> T {
    from.choose(random).unwrap().clone()
}

fn random_ending(random: &mut StdRng, effect: &Effect) -> Option<Ending> {
    let agent = |end| Some(Agent(end));
    let could_not = (1, RequirementResult::CouldNotCheck);
    match (effect, random.random_range(0..24)) {
        (_, 0..10) => None,
        (Effect::StartAgentRun(_), kind) => match kind {
            10 | 11 => Some(not_passed("January is wrong.")),
            12 | 13 => Some(question(&random.random::<u32>().to_string())),
            14 => Some(outcome(OutcomeResult::Cannot {
                reason: "No.".into(),
            })),
            15 => Some(outcome(OutcomeResult::NeedsStudio {
                studio: Plan,
                reason: "It is unclear.".into(),
            })),
            16 => agent(RunEnd::Hung),
            17 => agent(RunEnd::RateLimited { until: None }),
            18 => agent(RunEnd::Offline),
            19 => agent(RunEnd::NeedsSignIn),
            20 => Some(done(
                &[("One", "a.ts"), ("Two", "a.ts"), ("Three", "b.ts")],
                &[],
            )),
            21 => Some(done(&[], &[could_not])),
            _ => Some(crashed()),
        },
        (Effect::RunProjectTests(_), 10..18) | (Effect::CommitWork(_), 10..12) => {
            Some(Exit(Some(1)))
        }
        (Effect::RunProjectTests(_), 18..20) | (Effect::CommitWork(_), 12) => Some(Exit(None)),
        (Effect::UpdateFromBase(_), 10..16) => Some(Ending::Update(UpdateResult::Conflict {
            files: vec!["src/totals.ts".into()],
        })),
        (Effect::CheckGate(_), 10..20) => {
            use GateBlock::*;
            let blocks = [
                BaseMoved,
                TestsNotRun,
                TestsFailed,
                RequirementsOpen,
                RepositoryBusy,
            ];
            Some(Gate(vec![pick(random, &blocks)]))
        }
        (Effect::Merge { .. }, 10..16) => Some(Ending::Merge(MergeResult::Refused {
            sentence: "Totals.tsx has changes.".into(),
        })),
        (Effect::Merge { .. }, 16..20) => {
            Some(Ending::Merge(MergeResult::BaseMoved { to: "main2".into() }))
        }
        _ => None,
    }
}

fn random_answer(random: &mut StdRng) -> Answer {
    match random.random_range(0..16) {
        0..4 => option(random.random_range(0..3)),
        4 => text("Round it down."),
        5 | 6 => Answer::Merge,
        7 => change("Bigger"),
        8 | 9 => try_again(),
        10 => with_opus(),
        11 => Answer::LeaveOut,
        12 => switch(),
        13 => allow(true),
        14 => Answer::DoNotAllow,
        _ => Answer::UseSetup {
            setup: ProjectSetup::default(),
        },
    }
}

impl Moon {
    fn random_step(&mut self, random: &mut StdRng) {
        if self.board.threads.is_empty() {
            self.create("After all were deleted", &SHORT);
        }
        let threads: Vec<_> = self.board.threads.keys().copied().collect();
        let thread = pick(random, &threads);
        let cards = self.board.cards.values().rev();
        let cards: Vec<_> = cards.take(4).map(|card| card.id).collect();
        let event = match random.random_range(0..60) {
            0 => Self::request("Another one", &pick(random, &[&SHORT[..], &ALL[..]]), false),
            1 => Event::Pause(threads, PauseReason::ByPerson),
            2 => Event::Pause(vec![thread], limit(self.now + 5)),
            3..6 => Event::Resume(threads),
            6 => Event::KeepForLater(thread),
            7 => Event::Delete(thread),
            8 | 9 => Event::UndoDelete(thread),
            10 => base_moved(),
            11 => Event::PersonCommitted { thread, commits: 1 },
            12 => words_added(thread, "Use euros."),
            13 => change_requested(thread, "Bigger", &SHORT),
            14 => {
                self.now += 10_000;
                Event::Tick
            }
            15 => return self.restart(),
            16 => {
                self.limits.agent_places = random.random_range(0..4);
                Event::Tick
            }
            17 | 18 => Event::Start(thread),
            19 => {
                let error = pick(random, &[ErrorCode::E16, ErrorCode::E17]);
                worktree_failed(thread, error, "")
            }
            20..32 if !cards.is_empty() => Event::CardAnswered {
                card: pick(random, &cards),
                answer: random_answer(random),
            },
            kind => {
                // Agents do not end in the order they started in.
                let ends_later = random.random_range(0..=self.pending.len());
                self.pending.rotate_left(ends_later);
                let Some(effect) = self.next() else {
                    return;
                };
                self.pending.insert(0, effect.clone());
                match (kind, &effect) {
                    (32..36, Effect::StartAgentRun(run)) => {
                        asks(*run, pick(random, &["npm i zod", "curl"]), false)
                    }
                    (32..36, Effect::CommitWork(run)) => asks(*run, "package.json", true),
                    (36, Effect::StartAgentRun(run)) => {
                        let step = self.board.agent_runs[run].step_run;
                        self.command_ended(step, "npm start", None)
                    }
                    _ => {
                        self.pending.remove(0);
                        let ending = random_ending(random, &effect);
                        let (_, name, _) = self.about(&effect).unwrap();
                        self.script = ending.map(|ending| (name, ending)).into_iter().collect();
                        // Nobody waits for a late refusal: the next commit takes that work along.
                        let late = matches!(effect, Effect::CommitWork(_));
                        let result = self.end(effect);
                        assert!(result.is_ok() || late, "{result:?} {:?}", self.events);
                        return;
                    }
                }
            }
        };
        // Many of these do not fit the state, which is part of the test.
        self.send(event).ok();
    }

    /// The person says yes to everything, so every thread has to come to its Ready card.
    fn finish_everything(&mut self) {
        self.limits.agent_places = 3;
        self.now += 10_000;
        self.send(Event::Tick).ok();
        self.board
            .projects
            .get_mut(&PROJECT)
            .unwrap()
            .setup
            .approved_at = Some(0);
        for _ in 0..12 {
            self.play();
            for thread in self.board.threads.clone().into_values() {
                let Some(card) = self.board.open_card(thread.id).cloned() else {
                    match thread.state {
                        Th::Paused { .. } => self.ok(Event::Resume(vec![thread.id])),
                        Th::Later { .. } => self.ok(Event::Start(thread.id)),
                        _ => {}
                    }
                    continue;
                };
                let yes = match card.body {
                    CardBody::Ready(_) => continue,
                    CardBody::Stuck { .. } | CardBody::Stopped { .. } => try_again(),
                    CardBody::Allow(_) => allow(false),
                    _ => option(0),
                };
                self.answer(thread.id, yes);
            }
        }
        for thread in self.board.threads.values() {
            let over = matches!(thread.state, Th::Ready | Th::Done { .. });
            assert!(over, "{:?} after {:?}", thread, self.events);
        }
    }
}

fn asks(run: AgentRunId, what: &str, after_the_fact: bool) -> Event {
    Event::AgentRunAsks {
        run,
        card: AllowCard {
            agent_run: run,
            line: PolicyLine::Pp05,
            what: what.into(),
            after_the_fact,
        },
    }
}

/// After every event `Moon::check` looks at the rules, and at the end every thread can still be
/// finished. The number in a failure is the seed.
// Covers: SBR-07, SBR-10, SBR-11, SBR-17
#[test]
fn random_events_never_break_a_rule() {
    let sequences = 10_000;
    std::thread::scope(|scope| {
        for worker in 0..4 {
            scope.spawn(move || {
                for seed in (worker..sequences).step_by(4) {
                    let failed = std::panic::catch_unwind(|| random_sequence(seed)).is_err();
                    assert!(!failed, "seed {seed}");
                }
            });
        }
    });
}

fn random_sequence(seed: u64) {
    let mut random = StdRng::seed_from_u64(seed);
    let (mut moon, _) = Moon::with_thread(&SHORT);
    moon.create("Second", &ALL);
    moon.create("Third", &SHORT);
    for _ in 0..random.random_range(0..50) {
        if let Some(effect) = moon.next() {
            moon.end(effect).unwrap();
        }
    }
    for _ in 0..60 {
        moon.random_step(&mut random);
    }
    // Ten times as slow as the rest, so only some of them.
    if seed.is_multiple_of(10) {
        moon.finish_everything();
    }
}

// ----- T-TH: threads -----

// Covers: FR-THR-01, SBR-05
#[test]
fn t_th_01_new_work_waits_with_a_number_and_the_exact_words() {
    let (mut moon, first) = Moon::with_thread(&SHORT);
    let second = moon.create("Second", &ALL);
    let row = &moon.board.threads[&second];
    assert_eq!((moon.board.threads[&first].number, row.number), (1, 2));
    assert_eq!(&row.state, &Th::Waiting);
    assert_eq!(row.route_reason.as_str(), "It is a small fix.");
    assert_eq!((&row.branch, &row.worktree), (&None, &None));
    moon.assert_sessions(second, &[(Research, Se::Waiting)]);
    assert_eq!(moon.kept(second, WORDS), Some(MESSAGE));
}

#[test]
fn t_th_02_work_for_later_does_not_run() {
    let mut moon = Moon::new();
    moon.ok(Moon::request("Someday", &SHORT, true));
    let thread = *moon.board.threads.keys().next().unwrap();
    assert_eq!(moon.kept(thread, WORDS), Some(MESSAGE));
    moon.play();
    let reason = LaterReason::SavedByRequest;
    assert_eq!(moon.state(thread), &Th::Later { reason });
    let row = &moon.board.threads[&thread];
    assert_eq!((row.number, row.name.as_str()), (1, "Someday"));
    assert_eq!(row.route, SHORT);
    assert_eq!(row.route_reason, "It is a small fix.");
    assert_eq!(moon.sessions(thread), vec![]);
    moon.assert_played("");
}

#[test]
fn t_th_03_a_saved_thread_starts_without_a_second_research() {
    let (mut moon, thread) = Moon::with_thread(&[Research, Build, Test, Release]);
    moon.play();
    assert!(matches!(
        moon.card(thread).body,
        CardBody::Build {
            recommended: true,
            ..
        }
    ));
    moon.answer(thread, option(1));
    let reason = LaterReason::ResearchDone;
    assert_eq!(moon.state(thread), &Th::Later { reason });
    moon.played();
    moon.ok(Event::Start(thread));
    assert_eq!(moon.state(thread), &Th::Waiting);
    moon.until("Review the code");
    moon.assert_played("prepare, Split into tasks, Write the code");
}

// Covers: SBR-10
#[test]
fn t_th_04_a_free_slot_goes_to_the_furthest_thread_then_to_the_oldest() {
    let (mut moon, first) = Moon::with_thread(&SHORT);
    moon.limits.threads_at_once = 1;
    let (second, third) = (moon.create("2", &SHORT), moon.create("3", &SHORT));
    assert!(moon.send(Event::Start(second)).is_err());
    moon.until("Write the code");
    assert_eq!(moon.state(first), &Th::Working);
    moon.assert_sessions(first, &[(Build, Se::Running)]);
    assert!(moon.send(Event::Start(second)).is_err());
    moon.pause(first);
    moon.until("Check every requirement");
    assert_eq!(moon.state(second), &Th::Working);
    moon.pause(second);
    moon.ok(Event::Resume(vec![first, second]));
    assert_eq!(next_threads(&moon.board, moon.limits), [second]);
    moon.limits.threads_at_once = 9;
    assert_eq!(
        next_threads(&moon.board, moon.limits),
        [second, first, third]
    );
}

#[test]
fn t_th_05_a_finished_session_leads_to_the_next_studio() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let run = moon.agent("Review the code");
    let Agent(end) = done(&[], &[]) else { return };
    moon.pending.clear();
    moon.pending.push(Effect::CommitWork(run));
    moon.ok(ended(run, end));
    moon.ok(Event::WorkCommitted { run, commit: None });
    assert_eq!(moon.state(thread), &Th::Waiting);
    moon.assert_sessions(thread, &[(Build, Se::Done), (Test, Se::Waiting)]);
    moon.play();
    assert_eq!(
        moon.sessions(thread),
        SHORT.map(|studio| (studio, Se::Done))
    );
}

// Covers: SBR-07, FR-CARD-01
#[test]
fn t_th_06_a_question_opens_one_card_and_frees_the_slot() {
    let (mut moon, asking) = Moon::with_thread(&SHORT);
    let other = moon.create("Other", &SHORT);
    moon.limits.threads_at_once = 1;
    moon.write(vec![("Write the code", question("Which month?"))]);
    moon.play();
    assert_eq!(moon.state(asking), &Th::NeedsYou);
    assert_eq!(moon.state(other), &Th::Ready);
    assert_eq!(moon.question(asking), "Which month?");
    assert_eq!(moon.board.needs_you(Some(PROJECT)), [asking, other]);
}

#[test]
fn t_th_07_an_answer_goes_on_where_it_stopped() {
    let (mut moon, thread) = Moon::played_with(vec![("Write the code", question("Which month?"))]);
    moon.played();
    moon.answer(thread, text("the one after december"));
    assert_eq!(moon.state(thread), &Th::Waiting);
    let saved = |card: &Card| card.answer == Some(text("the one after december"));
    assert!(moon.board.cards.values().any(saved));
    moon.until("tests");
    moon.assert_played("Write the code, Review the code");
}

// Covers: SBR-14
#[test]
fn t_th_08_an_open_gate_after_release_opens_the_ready_card() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.until("gate");
    assert_eq!(moon.state(thread), &Th::Working);
    moon.finishes(thread);
    assert_eq!(moon.card(thread).body, CardBody::Ready(ready_card()));
    assert_eq!(moon.working(), 0);
}

// Covers: SBR-01, SBR-02
#[test]
fn t_th_09_merge_is_asked_for_once_with_the_commit_of_the_card() {
    let (mut moon, thread) = ready();
    let card = moon.card(thread).id;
    moon.answer(thread, Answer::Merge);
    assert_eq!(moon.state(thread), &Th::Merging);
    let (commit, base) = ("head".into(), "main1".into());
    assert_eq!(
        moon.effects,
        [Effect::Merge {
            thread,
            commit,
            base
        }]
    );
    let answer = Answer::Merge;
    assert!(moon.send(Event::CardAnswered { card, answer }).is_err());
    assert!(moon.send(Event::Delete(thread)).is_err());
}

// Covers: FR-THR-08
#[test]
fn t_th_10_a_merged_thread_is_done_and_cleaned_up() {
    let (mut moon, thread) = ready();
    moon.answer(thread, Answer::Merge);
    moon.play();
    assert!(matches!(moon.state(thread), Th::Done { .. }));
    let version = |change: &Change| matches!(change, Change::ThreadVersion(row) if row.version == 1 && row.merge_commit.is_some() && row.merged_at.is_some());
    assert!(moon.changes.iter().any(version));
    let expected = [Effect::RunAfterMerge(thread), clean_up(thread, true)];
    assert_eq!(moon.effects, expected);
}

#[test]
fn t_th_11_a_refused_merge_comes_back_with_the_reason() {
    let (mut moon, thread) = ready();
    let sentence = String::from("Totals.tsx has changes.");
    let merge_problem = Some(sentence.clone());
    moon.write(vec![(
        "merge",
        Ending::Merge(MergeResult::Refused { sentence }),
    )]);
    moon.answer(thread, Answer::Merge);
    moon.finishes(thread);
    let card = ReadyCard {
        merge_problem,
        ..ready_card()
    };
    assert_eq!(moon.card(thread).body, CardBody::Ready(card));
}

// Covers: FR-MRG-04
#[test]
fn t_th_12_a_moved_base_updates_and_tests_again_without_agents() {
    let (mut moon, thread) = ready();
    let old = moon.card(thread).id;
    let (project, to) = (PROJECT, "main1".into());
    moon.ok(Event::BaseMoved { project, to });
    assert_eq!((moon.state(thread), moon.changes.len()), (&Th::Ready, 0));
    moon.ok(base_moved());
    assert_eq!(moon.state(thread), &Th::Waiting);
    let because = moon.board.cards[&old].withdrawn_because.as_deref();
    assert_eq!(because, Some("main changed, so Release runs again."));
    moon.play();
    moon.assert_played("update, tests, gate");
    assert_eq!(moon.state(thread), &Th::Ready);
}

// Covers: FR-ROUTE-05, FR-THR-08, FR-MRG-05, SBR-15
#[test]
fn t_th_13_a_change_builds_and_tests_again() {
    let (mut moon, thread) = ready();
    let frame = Some(PathBuf::from("frames/7.png"));
    moon.answer(
        thread,
        Answer::AskForChange {
            text: "Bigger".into(),
            frame: frame.clone(),
        },
    );
    let asked = |change: &Change| matches!(change, Change::ThreadWords(words) if words.text == "Bigger" && words.frame == frame);
    assert!(moon.changes.iter().any(asked));
    assert_eq!(moon.state(thread), &Th::Waiting);
    assert_eq!(moon.board.threads[&thread].version, 1);
    let results = |moon: &Moon| -> Vec<_> {
        let rows = moon.board.requirements.values();
        rows.map(|row| (row.thread_version, row.result)).collect()
    };
    assert_eq!(results(&moon), [(1, RequirementResult::NotRun)]);
    moon.play();
    let all = "Split into tasks, Write the code, Review the code, tests, Check every requirement, update, tests, Record the feature, Write the release note, gate";
    moon.assert_played(all);
    moon.answer(thread, Answer::Merge);
    moon.play();
    moon.played();
    let change = |route| change_requested(thread, "Smaller", route);
    assert!(moon.send(change(&[Build, Release])).is_err());
    moon.ok(change(&[Research, Build, Test, Release]));
    let row = &moon.board.threads[&thread];
    assert_eq!((row.version, row.route.as_slice()), (2, &SHORT[..]));
    assert_eq!(row.branch, None, "the merge took it away");
    let kept = [
        (1, RequirementResult::Passed),
        (2, RequirementResult::NotRun),
    ];
    assert_eq!(results(&moon), kept);
    moon.play();
    moon.assert_played(&format!("prepare, {all}"));
}

// Covers: FR-CTRL-02, E-03
#[test]
fn t_th_14_pause_stops_what_works_or_waits_and_nothing_else() {
    let (mut moon, asking) = Moon::with_thread(&SHORT);
    moon.write(vec![("Split into tasks", question("Which month?"))]);
    moon.play();
    let (works, waits) = (moon.create("2", &SHORT), moon.create("3", &SHORT));
    moon.limits.threads_at_once = 1;
    let run = moon.agent("Write the code");
    moon.ok(Event::Pause(
        vec![asking, works, waits],
        PauseReason::ByPerson,
    ));
    let reason = PauseReason::ByPerson;
    let paused = Th::Paused { reason };
    assert_eq!(
        [works, waits].map(|thread| moon.state(thread)),
        [&paused, &paused]
    );
    assert_eq!(moon.state(asking), &Th::NeedsYou);
    assert_eq!(moon.effects, [Effect::StopAgentRuns(vec![run])]);
    moon.play();
    assert_eq!(moon.state(works), &paused);
    let offline = moon.create("4", &SHORT);
    moon.write(vec![("Split into tasks", Agent(RunEnd::Offline))]);
    moon.play();
    let reason = PauseReason::Offline;
    assert_eq!(moon.state(offline), &Th::Paused { reason });
    assert!(moon.board.open_card(offline).is_none());
}

// Covers: FR-CTRL-02
#[test]
fn t_th_15_resume_goes_on_with_the_step_and_a_limit_ends_by_itself() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.until("Write the code");
    moon.played();
    moon.ok(Event::Pause(vec![thread], limit(5_000)));
    assert!(moon.send(Event::Tick).is_err());
    moon.now = 5_000;
    moon.ok(Event::Tick);
    assert_eq!(moon.state(thread), &Th::Waiting);
    moon.until("Write the code");
    moon.pause(thread);
    moon.now = 9_000_000;
    assert!(moon.send(Event::Tick).is_err());
    moon.resume(thread);
    moon.until("tests");
    moon.assert_played("Write the code, Review the code");
}

// Covers: SBR-07
#[test]
fn t_th_16_keep_for_later_drops_only_what_is_not_finished() {
    for stage in ["Check every requirement", "question", "ready", "paused"] {
        let (mut moon, thread) = Moon::with_thread(&SHORT);
        match stage {
            "ready" => moon.play(),
            "question" => {
                moon.write(vec![("Check every requirement", question("Which month?"))]);
                moon.play();
            }
            _ => drop(moon.until("Check every requirement")),
        }
        if stage == "paused" {
            moon.pause(thread);
        }
        let card = moon.board.open_card(thread).map(|card| card.id);
        moon.ok(Event::KeepForLater(thread));
        let reason = LaterReason::PutAside;
        assert_eq!(moon.state(thread), &Th::Later { reason });
        let test = if stage == "ready" {
            Se::Done
        } else {
            Se::Dropped
        };
        assert_eq!(
            moon.sessions(thread)[..2],
            [(Build, Se::Done), (Test, test)]
        );
        assert!(card.is_none_or(|card| moon.board.cards[&card].state == CardState::Withdrawn));
        assert!(moon.effects.contains(&clean_up(thread, false)));
        moon.ok(Event::Start(thread));
        moon.finishes(thread);
    }
}

// Covers: FR-THR-06
#[test]
fn t_th_17_a_deleted_thread_is_removed_after_nine_seconds() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let run = moon.agent("Write the code");
    moon.ok(Event::Delete(thread));
    assert_eq!(moon.effects, [Effect::StopAgentRuns(vec![run])]);
    assert!(matches!(moon.state(thread), Th::Deleted { .. }));
    moon.now += 8_000;
    // The pointer is on the toast.
    moon.ok(Event::Delete(thread));
    moon.now += 8_000;
    assert!(moon.send(Event::Tick).is_err());
    moon.now += 1_000;
    moon.ok(Event::Tick);
    assert_eq!(moon.changes, [Change::RemoveThread(thread)]);
    assert_eq!(moon.effects, [clean_up(thread, true)]);
    assert!(moon.board.threads.is_empty() && moon.board.agent_runs.is_empty());
    let (mut moon, thread) = ready();
    moon.answer(thread, Answer::Merge);
    moon.play();
    moon.ok(Event::Delete(thread));
    moon.now += 9_000;
    moon.ok(Event::Tick);
    assert_eq!(moon.effects, []);
}

// Covers: FR-THR-06
#[test]
fn t_th_18_undo_brings_everything_back() {
    let (mut moon, thread) = ready();
    let body = moon.card(thread).body.clone();
    moon.ok(Event::Delete(thread));
    assert!(moon.board.open_card(thread).is_none());
    moon.ok(Event::UndoDelete(thread));
    assert_eq!(moon.state(thread), &Th::Ready);
    assert_eq!(&moon.card(thread).body, &body);
    moon.ok(Event::KeepForLater(thread));
    moon.ok(Event::Delete(thread));
    moon.ok(Event::UndoDelete(thread));
    assert!(matches!(moon.state(thread), Th::Later { .. }));
    moon.ok(Event::Start(thread));
    moon.until("update");
    moon.ok(Event::Delete(thread));
    moon.ok(Event::UndoDelete(thread));
    assert_eq!(moon.state(thread), &Th::Waiting);
    assert!(moon.send(Event::UndoDelete(thread)).is_err());
}

fn ready() -> (Moon, ThreadId) {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.play();
    moon.played();
    (moon, thread)
}

// ----- T-SE: sessions -----

// Covers: SBR-12
#[test]
fn t_se_01_a_session_keeps_the_setup_it_started_with() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    assert!(
        moon.send(Event::Start(thread)).is_err(),
        "no setup was copied yet"
    );
    moon.until("Write the code");
    let build = moon.session(thread, Se::Running).unwrap().clone();
    assert!(build.started_at.is_some());
    moon.write(vec![("tests", Exit(Some(1)))]);
    moon.until("tests");
    moon.until("Write the code");
    let again = moon.session(thread, Se::Running).unwrap();
    assert_eq!((again.id, again.times_reopened), (build.id, 1));
    assert_eq!(&again.setup, &build.setup);
    assert_eq!(again.started_at, build.started_at);
}

// Covers: FR-SES-02, SBR-07
#[test]
fn t_se_02_other_agents_finish_and_the_second_question_follows_the_first() {
    for later_agent_first in [false, true] {
        let (mut moon, thread) = Moon::with_thread(&[Research, Build, Test, Release]);
        let asks = |asked| ("Compare what exists", question(asked));
        moon.write(vec![asks("First?"), asks("Second?")]);
        moon.until("Compare what exists");
        if later_agent_first {
            moon.pending.reverse();
        }
        moon.play_one();
        assert_eq!(moon.state(thread), &Th::NeedsYou);
        assert_eq!(moon.board.agents_running(), 1);
        moon.assert_sessions(thread, &[(Research, Se::NeedsYou)]);
        moon.play();
        for asked in ["First?", "Second?"] {
            assert_eq!(moon.question(thread), asked);
            moon.answer(thread, option(0));
        }
        assert_eq!(moon.state(thread), &Th::Waiting);
        moon.play();
        assert!(matches!(moon.card(thread).body, CardBody::Build { .. }));
    }
}

#[test]
fn t_se_03_an_answer_lets_the_session_wait_for_a_slot() {
    let (mut moon, thread) =
        Moon::played_with(vec![("Split into tasks", question("Which month?"))]);
    moon.answer(thread, option(1));
    moon.assert_sessions(thread, &[(Build, Se::Waiting)]);
}

#[test]
fn t_se_04_pause_takes_a_waiting_and_a_running_session() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    for running in [false, true] {
        if running {
            moon.until("Split into tasks");
        }
        moon.pause(thread);
        moon.assert_sessions(thread, &[(Build, Se::Paused)]);
        moon.resume(thread);
    }
}

#[test]
fn t_se_05_resume_lets_the_session_wait_for_a_slot() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.until("Split into tasks");
    moon.pause(thread);
    moon.resume(thread);
    moon.assert_sessions(thread, &[(Build, Se::Waiting)]);
}

#[test]
fn t_se_06_the_last_step_ends_the_session_with_one_sentence() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.until("Review the code");
    moon.until("commit");
    moon.play_one();
    let sentence = "All good.".into();
    assert_eq!(moon.effects, [Effect::TellMainAgent { thread, sentence }]);
    let build = moon.session(thread, Se::Done).unwrap();
    assert_eq!(build.summary.as_deref(), Some("All good."));
    assert_eq!(build.ended_at, Some(moon.now));
}

/// Test has just found a mistake.
fn sent_back() -> (Moon, ThreadId) {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.write(vec![(
        "Check every requirement",
        not_passed("January is 30 hours."),
    )]);
    moon.until("Check every requirement");
    moon.play_one();
    moon.played();
    (moon, thread)
}

// Covers: FR-SES-04
#[test]
fn t_se_07_the_session_that_found_a_mistake_is_on_hold() {
    let (moon, thread) = sent_back();
    moon.assert_sessions(thread, &[(Build, Se::Waiting), (Test, Se::OnHold)]);
    assert_eq!(moon.state(thread), &Th::Waiting);
}

// Covers: FR-SES-04
#[test]
fn t_se_08_build_opens_again_from_the_repairing_step() {
    let (mut moon, _) = sent_back();
    let repair = moon.last_step(Build, 1);
    assert_eq!((repair.state, repair.attempt), (St::NotStarted, 2));
    assert_eq!(repair.problems[0].sentence, "January is 30 hours.");
    moon.until("tests");
    moon.assert_played("Write the code, Review the code");
}

// Covers: SBR-15
#[test]
fn t_se_09_the_session_on_hold_runs_its_commands_and_the_check_again() {
    let (mut moon, thread) = sent_back();
    moon.until("Check every requirement");
    moon.assert_sessions(thread, &[(Build, Se::Done), (Test, Se::Running)]);
    moon.assert_played("Write the code, Review the code, tests");
}

#[test]
fn t_se_10_a_new_version_drops_every_old_session_and_keeps_it_readable() {
    let (mut moon, thread) = ready();
    let steps = moon.board.step_runs.len();
    moon.answer(thread, change("Bigger"));
    let dropped = SHORT.map(|studio| (studio, Se::Dropped));
    assert_eq!(moon.sessions(thread)[..3], dropped);
    assert_eq!(moon.sessions(thread)[3..], [(Build, Se::Waiting)]);
    assert_eq!(moon.board.step_runs.len(), steps);
}

// ----- T-ST: steps -----

// Covers: SBR-11, FR-CTRL-03, FR-SES-02
#[test]
fn t_st_01_a_step_starts_its_copies_as_places_get_free() {
    let (mut moon, thread) = Moon::with_thread(&[Research, Build, Test, Release]);
    moon.limits.agent_places = 1;
    let first = moon.agent("Compare what exists");
    let states = |moon: &Moon| -> Vec<_> {
        moon.board
            .agent_runs
            .values()
            .map(|run| run.state)
            .collect()
    };
    assert_eq!(moon.steps(Research)[0].state, St::Running);
    assert_eq!(states(&moon), [Run::Running, Run::Queued]);
    moon.limits.agent_places = 0;
    moon.pending.remove(0);
    moon.end(Effect::StartAgentRun(first)).unwrap();
    assert_eq!(states(&moon), [Run::Finished, Run::Queued]);
    moon.limits.agent_places = 1;
    moon.ok(Event::Tick);
    assert_eq!(states(&moon), [Run::Finished, Run::Running]);
    assert_eq!(moon.steps(Research).len(), 1, "the step waits for both");
    moon.play();
    assert_eq!(moon.state(thread), &Th::NeedsYou);
}

// Covers: SBR-16
#[test]
fn t_st_02_a_passed_step_is_saved_before_the_next_one_starts() {
    let (mut moon, _) = Moon::with_thread(&SHORT);
    moon.until("Split into tasks");
    let effect = moon.until("commit");
    assert_eq!(moon.steps(Build).len(), 1);
    moon.pending.clear();
    moon.end(effect).unwrap();
    let steps = moon.steps(Build);
    assert_eq!((steps[0].state, steps[1].state), (St::Done, St::Running));
    assert!(steps[0].commit_after.is_some());
    assert!(matches!(moon.effects[..], [Effect::StartAgentRun(_)]));
}

fn failing_checks() -> [(&'static str, Ending, &'static str); 3] {
    let last_day = "The last day is missing.";
    [
        ("Review the code", not_passed(last_day), last_day),
        ("Check every requirement", not_passed(last_day), last_day),
        ("tests", Exit(Some(2)), "The command ended with 2."),
    ]
}

// Covers: SBR-08, SBR-09, FR-SES-04, FR-SES-05
#[test]
fn t_st_03_a_check_sends_back_at_most_twice() {
    let (moon, _) = sent_back();
    let check = moon.last_step(Test, 1);
    assert_eq!((check.state, check.times_sent_back), (St::SentBack, 1));
    assert_eq!(moon.last_step(Build, 2).state, St::NotStarted);
    for (check, ending, _) in failing_checks() {
        let (mut moon, thread) = Moon::played_with(vec![(check, ending); 2]);
        assert_eq!(moon.state(thread), &Th::Ready, "{check}");
        assert_eq!(
            moon.played().matches("Write the code").count(),
            3,
            "{check}"
        );
    }
}

// Covers: SBR-08, SBR-09, FR-CARD-07
#[test]
fn t_st_04_a_check_that_fails_a_third_time_is_stuck() {
    for (check, ending, sentence) in failing_checks() {
        let (moon, thread) = Moon::played_with(vec![(check, ending); 3]);
        let (times, problem, _) = moon.stuck(thread);
        assert_eq!((times, problem), (3, sentence), "{check}");
        let opus = model("claude-code", "opus");
        assert!(
            matches!(&moon.card(thread).body, CardBody::Stuck { stronger_model: Some(model), .. } if *model == opus)
        );
    }
}

// Covers: E-01, E-02, E-20, FR-ERR-01, SBR-17
#[test]
fn t_st_05_an_agent_that_dies_is_started_once_more() {
    let last_text = String::from("I think I am done");
    for end in [
        crashed(),
        Agent(RunEnd::Hung),
        Agent(RunEnd::NoOutcome { last_text }),
    ] {
        let (moon, thread) = Moon::played_with(vec![("Write the code", end.clone())]);
        assert_eq!(moon.state(thread), &Th::Ready);
        let (mut moon, thread) = Moon::played_with(vec![
            ("Write the code", end.clone()),
            ("Write the code", end),
        ]);
        let sentence = "Claude Code stopped twice while Developer was working.";
        assert_eq!(moon.stopped(thread).1, sentence);
        moon.answer(thread, switch());
        let run = moon.agent("Write the code");
        assert_eq!(moon.board.agent_runs[&run].provider, "codex");
        moon.finishes(thread);
    }
}

#[test]
fn t_st_05_try_again_allows_one_more_death_also_with_a_task_in_the_queue() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.limits.agent_places = 1;
    let mut script = vec![("Write the code", crashed()); 4];
    script.push(("Split into tasks", done(&TWO_TASKS, &[])));
    moon.write(script);
    for left in [2, 0] {
        moon.play();
        assert_eq!(moon.stopped(thread).0, ErrorCode::E01);
        assert_eq!(moon.script.len(), left);
        moon.answer(thread, try_again());
    }
    moon.finishes(thread);
}

// Covers: SBR-08, SBR-12, FR-CARD-07
#[test]
fn t_st_06_an_answer_to_stuck_gives_all_tries_back() {
    let review = ("Review the code", not_passed("The last day is missing."));
    let (mut moon, thread) = Moon::played_with(vec![review; 5]);
    moon.answer(thread, with_opus());
    let run = moon.agent("Write the code");
    assert_eq!(moon.board.agent_runs[&run].model, "opus");
    assert_eq!(moon.problem(run, 0).sentence, "The last day is missing.");
    moon.play();
    assert_eq!(
        moon.state(thread),
        &Th::Ready,
        "sent back twice more, then passed"
    );
}

// ----- T-CA: cards -----

// Covers: FR-CARD-01
#[test]
fn t_ca_01_a_card_opens_with_a_notice() {
    let (moon, thread) = Moon::played_with(vec![("Split into tasks", question("Which month?"))]);
    let card = moon.card(thread);
    assert_eq!((card.state, card.opened_at), (CardState::Open, moon.now));
    assert_eq!(
        card.session,
        moon.session(thread, Se::NeedsYou).map(|session| session.id)
    );
    assert_eq!(moon.effects, [Effect::Notify(card.id)]);
}

// Covers: FR-CARD-02, SBR-03
#[test]
fn t_ca_02_only_the_person_closes_a_card_and_only_once() {
    let (mut moon, thread) =
        Moon::played_with(vec![("Split into tasks", question("Which month?"))]);
    moon.refuses(
        thread,
        &[option(2), Answer::Merge, Answer::Wait, try_again()],
    );
    moon.now += 1_000_000_000;
    assert!(moon.send(Event::Tick).is_err());
    let card = moon.card(thread).id;
    moon.answer(thread, option(1));
    let row = &moon.board.cards[&card];
    assert_eq!(row.state, CardState::Answered);
    assert_eq!(&row.answer, &Some(option(1)));
    assert_eq!(row.closed_at, Some(moon.now));
    let answer = option(0);
    assert!(moon.send(Event::CardAnswered { card, answer }).is_err());
}

#[test]
fn t_ca_03_a_card_that_no_longer_fits_is_withdrawn_with_the_reason() {
    let changes: [(fn(ThreadId) -> Event, &str); 5] = [
        (Event::Delete, "The thread was deleted."),
        (Event::KeepForLater, "The thread is kept for later."),
        (|_| base_moved(), "main changed, so Release runs again."),
        (
            |thread| Event::PersonCommitted { thread, commits: 2 },
            "You added commits, so Release runs again.",
        ),
        (
            |thread| change_requested(thread, "Bigger", &SHORT),
            "You asked for a change.",
        ),
    ];
    for (event, because) in changes {
        let (mut moon, thread) = ready();
        let card = moon.card(thread).id;
        moon.ok(event(thread));
        let row = &moon.board.cards[&card];
        assert_eq!(row.state, CardState::Withdrawn);
        assert_eq!(row.closed_at, Some(moon.now));
        assert_eq!(row.withdrawn_because.as_deref(), Some(because));
    }
}

// ----- Rules -----

// Covers: SBR-05, SBR-06
#[test]
fn sbr_06_build_and_release_stay_and_only_the_person_leaves_test_out() {
    let mut moon = Moon::new();
    for route in [
        &[Test, Build, Release][..],
        &[Build, Test],
        &[Test, Release],
        &[Build, Release],
        &[Build, Build, Test, Release],
    ] {
        assert!(
            moon.send(Moon::request("Wrong", route, false)).is_err(),
            "{route:?}"
        );
    }
    for by_person in [false, true] {
        let mut event = Moon::request("No test", &[Build, Release], false);
        if let Event::ThreadRequested { left_out, .. } = &mut event {
            let reason = "It is a typo.".into();
            left_out.push(LeftOutStudio {
                studio: Test,
                reason,
                by_person,
            });
        }
        assert_eq!(moon.send(event).is_ok(), by_person);
    }
}

// Covers: SBR-14, SBR-15, FR-MRG-01
#[test]
fn sbr_14_a_closed_gate_never_shows_a_merge_button() {
    use GateBlock::*;
    for (block, ran) in [
        (BaseMoved, "update, tests, gate"),
        (TestsNotRun, "update, tests, gate"),
        (TestsFailed, "update, tests, gate"),
        (RequirementsOpen, ""),
        (AgentsRunning, ""),
    ] {
        let (mut moon, thread) = Moon::with_thread(&SHORT);
        moon.write(vec![("gate", Gate(vec![block]))]);
        moon.until("gate");
        moon.played();
        // A test on another commit proves nothing about this one.
        for step in moon.board.step_runs.values_mut() {
            if let Some(result) = &mut step.command {
                result.commit = "older".into();
            }
        }
        moon.play();
        if ran.is_empty() {
            assert_eq!(moon.stopped(thread).0, ErrorCode::Moon);
            moon.played();
            moon.answer(thread, try_again());
            moon.play();
            let test_again = moon.played().contains("Check every requirement");
            assert_eq!(test_again, block == RequirementsOpen);
        } else {
            moon.assert_played(&format!("gate, {ran}"));
        }
        assert_eq!(moon.state(thread), &Th::Ready);
    }
    let (moon, thread) = Moon::played_with(vec![("gate", Gate(vec![RepositoryBusy]))]);
    assert!(
        matches!(&moon.card(thread).body, CardBody::Ready(card) if card.merge_problem.is_some())
    );
}

#[test]
fn sbr_18_nothing_passes_without_evidence() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let run = moon.agent("Check every requirement");
    let Agent(RunEnd::Outcome(mut outcome)) = done(&[], &[(1, RequirementResult::Passed)]) else {
        return;
    };
    if let OutcomeResult::Done { checks, .. } = &mut outcome.result {
        checks[0].evidence.clear();
    }
    moon.ok(ended(run, RunEnd::Outcome(outcome)));
    let result = |moon: &Moon| moon.board.requirements.values().next().unwrap().result;
    assert_eq!(result(&moon), RequirementResult::NotRun);
    let (moon, _) = ready();
    assert_eq!(result(&moon), RequirementResult::Passed);
    assert!(moon.board.threads.contains_key(&thread));
}

// ----- Functional requirements -----

#[test]
fn fr_thr_03_words_in_a_thread_are_kept_and_answered() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let typed = |moon: &mut Moon, expected: &str| {
        let row = Message {
            id: MESSAGE,
            project: PROJECT,
            thread: Some(thread),
            from: MessageFrom::Person,
            text: "Use euros.".into(),
            attachments: Vec::new(),
            at: 0,
            state: MessageState::Handled,
            created_threads: Vec::new(),
            card: None,
        };
        moon.board.apply(Change::Message(row));
        moon.ok(words_added(thread, "Use euros."));
        assert_eq!(moon.kept(thread, "Use euros."), Some(MESSAGE));
        let reply = moon.board.messages.values().next_back().unwrap();
        assert_eq!(reply.from, MessageFrom::Moon);
        assert_eq!(reply.text.as_str(), expected);
    };
    typed(&mut moon, "Noted. The next step reads it.");
    moon.ok(Event::KeepForLater(thread));
    typed(&mut moon, "Added to the note.");
    moon.ok(Event::Start(thread));
    moon.write(vec![("Write the code", question("Which month?"))]);
    moon.play();
    typed(&mut moon, "Noted. The card still waits for your answer.");
    assert_eq!(moon.state(thread), &Th::NeedsYou);
}

#[test]
fn fr_ses_03_tasks_that_share_a_file_never_overlap() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let tasks = [("One", "a.ts"), ("Two", "src/../a.ts"), ("Three", "b.ts")];
    let other = moon.create("Other", &SHORT);
    moon.limits.threads_at_once = 1;
    moon.write(vec![("Split into tasks", done(&tasks, &[]))]);
    moon.agent("Write the code");
    let running = |moon: &Moon| -> Vec<_> {
        let runs = moon.board.agent_runs.values();
        let runs = runs.filter(|run| run.state == Run::Running);
        runs.filter_map(|run| Some(run.task.as_ref()?.title.clone()))
            .collect()
    };
    assert_eq!(running(&moon), ["One", "Three"]);
    moon.play_one();
    assert_eq!(running(&moon), ["Three"], "One is not committed yet");
    let commit = moon.pending.pop().unwrap();
    moon.end(commit).unwrap();
    assert_eq!(running(&moon), ["Two", "Three"]);
    // The tasks of another thread are its own: it splits its work while these run.
    moon.limits.threads_at_once = 2;
    moon.give_slots();
    for _ in ["prepare", "Split into tasks", "commit"] {
        let effect = moon.pending.pop().unwrap();
        moon.end(effect).unwrap();
    }
    moon.finishes(thread);
    moon.finishes(other);
    let runs = moon.board.agent_runs.values();
    assert_eq!(runs.filter(|run| run.task.is_some()).count(), 4);
    // Only one developer for one task, however many copies are allowed.
    let (mut moon, _) = ready();
    assert_eq!(
        moon.board
            .agent_runs
            .values()
            .filter(|run| run.agent == "Developer")
            .count(),
        1
    );
    moon.played();
}

#[test]
fn fr_ses_05_no_command_is_no_mistake_and_a_slow_one_goes_to_the_person() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.board.projects.get_mut(&PROJECT).unwrap().setup.test = None;
    moon.finishes(thread);
    assert!(!moon.played().contains("tests"));
    let (mut moon, thread) = Moon::played_with(vec![("tests", Exit(None))]);
    let slow = "`npm test` took longer than 20 minutes.";
    assert_eq!(moon.stuck(thread), (0, slow, None));
    moon.played();
    moon.answer(thread, try_again());
    moon.until("Check every requirement");
    moon.assert_played("tests");
}

/// A thread whose reviewer is stuck.
fn stuck() -> (Moon, ThreadId) {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.add_requirement(thread, 2);
    moon.write(vec![
        (
            "Review the code",
            not_passed("The last day is missing.")
        );
        3
    ]);
    moon.play();
    moon.played();
    (moon, thread)
}

#[test]
fn fr_card_07_ac1_the_sentence_is_about_the_requirement_on_the_card() {
    let (link, total) = ("The link is broken.", "The total is wrong.");
    for (number, sentence) in [(Some(1), total), (None, link)] {
        let both = all_wrong(&[(link, None), (total, number)]);
        let (moon, thread) = Moon::played_with(vec![(REQUIREMENTS, both); 3]);
        let shown = moon.board.requirements.keys().next().copied();
        let shown = shown.filter(|_| number.is_some());
        assert_eq!(moon.stuck(thread), (3, sentence, shown));
    }
}

#[test]
fn fr_card_07_ac3_a_requirement_can_be_left_out() {
    let (mut moon, thread) = stuck();
    moon.answer(thread, Answer::LeaveOut);
    let saved = moon.board.threads.values().next_back().unwrap();
    assert_eq!(saved.name, "Requirement 1");
    assert!(
        matches!(saved.state, Th::Later { reason: LaterReason::LeftOut { from, .. } } if from == thread)
    );
    let saved = saved.id;
    assert!(moon.kept(saved, "Requirement 1").is_some());
    let results = moon.board.requirements.values().map(|row| row.result);
    assert_eq!(
        results.collect::<Vec<_>>(),
        [RequirementResult::LeftOut, RequirementResult::NotRun]
    );
    let run = moon.agent("Write the code");
    assert_eq!(moon.problem(run, 0).place, "R1");
    moon.finishes(thread);
}

// Covers: FR-THR-03
#[test]
fn fr_card_07_ac4_words_take_the_place_of_the_stuck_card() {
    let (mut moon, thread) = stuck();
    let card = moon.card(thread).id;
    moon.ok(words_added(thread, "Count the 31st."));
    assert_eq!(moon.board.cards[&card].state, CardState::Withdrawn);
    let run = moon.agent("Write the code");
    assert_eq!(moon.problem(run, 0).sentence, "Count the 31st.");
    let review = ("Review the code", not_passed("The last day is missing."));
    moon.write(vec![review; 2]);
    moon.finishes(thread);
}

fn asked(what: &str) -> (Moon, ThreadId, AgentRunId) {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let run = moon.agent("Write the code");
    moon.ok(asks(run, what, false));
    (moon, thread, run)
}

// Covers: SBR-03, SBR-10
#[test]
fn fr_card_09_an_allowed_agent_goes_on_at_once() {
    for (what, always) in [
        ("npm i zod", true),
        ("npm i zod && rm -rf /", false),
        ("a | sh", false),
        ("printf one; printf two", false),
    ] {
        let (mut moon, thread, run) = asked(what);
        assert_eq!(moon.state(thread), &Th::NeedsYou);
        moon.now += 1_000_000_000;
        assert!(moon.send(Event::Tick).is_err());
        moon.limits.threads_at_once = 0;
        moon.answer(thread, allow(true));
        assert_eq!(moon.effects, [permission(run, true, always)]);
        assert_eq!(moon.state(thread), &Th::Working);
        moon.limits.threads_at_once = 1;
        moon.finishes(thread);
    }
}

// Covers: SBR-17
#[test]
fn sbr_17_a_request_goes_away_with_its_agent_and_deaths_behind_a_card_count() {
    let (mut moon, thread, run) = asked("npm i zod");
    let card = moon.card(thread).id;
    let Agent(end) = crashed() else { return };
    moon.ok(ended(run, end.clone()));
    let because = moon.board.cards[&card].withdrawn_because.as_deref();
    assert_eq!(because, Some("The agent stopped."));
    moon.finishes(thread);

    let (mut moon, thread) = Moon::with_thread(&[Research, Build, Test, Release]);
    let asking = moon.agent("Compare what exists");
    for _ in 0..2 {
        moon.ok(asks(asking, "npm i zod", false));
        let runs = moon.board.agent_runs.values();
        let other = runs.map(|run| run.id).next_back().unwrap();
        moon.ok(ended(other, end.clone()));
        assert_eq!(moon.state(thread), &Th::NeedsYou);
        moon.answer(thread, allow(false));
    }
    assert_eq!(moon.stopped(thread).0, ErrorCode::E01);
}

// Covers: E-21
#[test]
fn e_21_a_second_no_to_the_same_request_stops_the_agent() {
    let (mut moon, thread, run) = asked("npm i zod");
    moon.answer(thread, Answer::DoNotAllow);
    assert_eq!(moon.effects, [permission(run, false, false)]);
    moon.ok(asks(run, "npm i lodash", false));
    moon.answer(thread, Answer::DoNotAllow);
    moon.ok(asks(run, "npm i zod", false));
    moon.answer(thread, Answer::DoNotAllow);
    assert!(moon.effects.contains(&Effect::StopAgentRuns(vec![run])));
    let sentence = "Developer cannot go on without this.";
    assert_eq!(
        moon.stopped(thread),
        (ErrorCode::E21, sentence, "npm i zod")
    );
    moon.answer(thread, allow(false));
    moon.finishes(thread);
}

// Covers: FR-CARD-10, SBR-15
#[test]
fn e_12_a_conflict_goes_to_build_or_to_the_person() {
    let everything = "Write the code, Review the code, tests, Check every requirement, update, tests, Record the feature, Write the release note, gate";
    let by_hand = "update, tests, Record the feature, Write the release note, gate";
    for (answer, ran) in [
        (option(0), everything),
        (text("Keep mine."), everything),
        (try_again(), by_hand),
    ] {
        let (mut moon, thread) = Moon::with_thread(&SHORT);
        let files = vec![PathBuf::from("Totals.tsx")];
        let conflict = UpdateResult::Conflict {
            files: files.clone(),
        };
        moon.write(vec![("update", Ending::Update(conflict))]);
        moon.play();
        let other_thread = None;
        assert_eq!(
            moon.card(thread).body,
            CardBody::Conflict {
                files,
                other_thread
            }
        );
        moon.played();
        moon.answer(thread, answer);
        moon.play();
        moon.assert_played(ran);
    }
}

// Covers: E-04, E-05, FR-CARD-11
#[test]
fn fr_card_11_ac2_one_card_for_every_thread_that_uses_the_cli() {
    for (noticed_by, end, sentence) in [
        // Signing out stops the second agent before it can notice.
        (1, RunEnd::NeedsSignIn, "Claude Code needs you to sign in."),
        (
            2,
            RunEnd::RateLimited { until: None },
            "Claude Code reached its limit.",
        ),
    ] {
        let (mut moon, first) = Moon::with_thread(&SHORT);
        let second = moon.create("Second", &SHORT);
        moon.write(vec![("Write the code", Agent(end.clone())); noticed_by]);
        moon.play();
        let card = moon.card(first).id;
        assert_eq!(moon.card(second).id, card);
        assert_eq!(moon.stopped(first).1, sentence);
        assert_eq!(moon.board.needs_you(None), [first, second]);
        moon.ok(Event::Delete(first));
        assert_eq!(moon.card(second).id, card, "the other thread still waits");
        moon.now += 9_000;
        moon.ok(Event::Tick);
        assert_eq!(moon.card(second).id, card, "the first thread is gone");
        let third = moon.create("Third", &SHORT);
        moon.write(vec![("Write the code", Agent(end))]);
        moon.play();
        assert_eq!(moon.card(third).id, card);
        moon.answer(second, try_again());
        moon.finishes(second);
        moon.finishes(third);
    }
}

// Covers: E-04, E-05, FR-CARD-11
#[test]
fn fr_card_11_ac2_another_error_of_the_same_cli_has_a_card_of_its_own() {
    let (limit, sign_in) = (RunEnd::RateLimited { until: None }, RunEnd::NeedsSignIn);
    let (e04, e05) = (ErrorCode::E04, ErrorCode::E05);
    for (ends, codes) in [
        ([&limit, &sign_in], [e05, e04]),
        ([&sign_in, &limit], [e04, e05]),
    ] {
        let [one, other] = ends.map(|end| vec![("Write the code", Agent(end.clone()))]);
        let (mut moon, first) = Moon::played_with(one);
        let (second, third) = (moon.create("2", &SHORT), moon.create("3", &SHORT));
        moon.write(other);
        moon.play();
        let shown = [first, second].map(|thread| moon.stopped(thread).0);
        assert_eq!(shown, codes);
        // Signing out also stops the third thread, and that is what its card has to say.
        let shares = moon.card(third) == moon.card(second);
        assert_eq!(shares, codes[1] == e04);
        for thread in [first, second] {
            moon.answer(thread, try_again());
            moon.finishes(thread);
        }
        moon.finishes(third);
    }
}

const REQUIREMENTS: &str = "Check every requirement";

// Covers: SBR-08
#[test]
fn sbr_08_a_question_of_a_check_costs_no_try_and_runs_the_same_check_again() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let wrong = || (REQUIREMENTS, not_passed("It shows 30."));
    moon.write(vec![
        wrong(),
        (REQUIREMENTS, question("Is 30 right?")),
        wrong(),
    ]);
    moon.play();
    let check = |moon: &Moon| {
        let step = *moon.steps(Test).last().unwrap();
        (step.step, step.state, step.times_sent_back)
    };
    assert_eq!(moon.state(thread), &Th::NeedsYou);
    assert_eq!(check(&moon), (1, St::Running, 1));
    let open = moon.board.requirements.values().next().unwrap();
    assert_eq!(open.result, RequirementResult::NotRun);
    moon.played();
    moon.answer(thread, option(0));
    moon.until("Write the code");
    moon.assert_played(REQUIREMENTS);
    moon.play();
    assert_eq!(moon.state(thread), &Th::Ready);
    assert_eq!(moon.steps(Test).len(), 6);
}

/// Test could not check these requirements.
fn unchecked(numbers: &[i64]) -> (Moon, ThreadId) {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.add_requirement(thread, 2);
    let checks: Vec<_> = [1, 2]
        .map(|number| match numbers.contains(&number) {
            true => (number, RequirementResult::CouldNotCheck),
            false => (number, RequirementResult::Passed),
        })
        .into();
    moon.write(vec![(REQUIREMENTS, done(&[], &checks)); 2]);
    moon.play();
    moon.played();
    (moon, thread)
}

fn assert_could_not_check(moon: &Moon, thread: ThreadId, sentence: &str) {
    let (times, problem, requirement) = moon.stuck(thread);
    assert_eq!((times, problem), (0, sentence));
    assert!(requirement.is_some());
    let step = *moon.steps(Test).last().unwrap();
    assert_eq!((step.state, step.times_sent_back), (St::Stuck, 0));
    moon.assert_sessions(thread, &[(Build, Se::Done), (Test, Se::NeedsYou)]);
}

#[test]
fn could_not_check_one_requirement_asks_the_person() {
    let (moon, thread) = unchecked(&[2]);
    assert_could_not_check(&moon, thread, "QA could not check this: R2 needs a phone.");
}

#[test]
fn could_not_check_several_requirements_is_one_card() {
    let (moon, thread) = unchecked(&[1, 2]);
    let sentence = "QA could not check this: R1 needs a phone, and 1 more.";
    assert_could_not_check(&moon, thread, sentence);
}

#[test]
fn could_not_check_try_again_runs_the_check_itself_and_may_ask_again() {
    let (mut moon, thread) = unchecked(&[2]);
    moon.refuses(thread, &[Answer::LeaveOut]);
    moon.answer(thread, try_again());
    moon.play();
    moon.assert_played(REQUIREMENTS);
    assert_could_not_check(&moon, thread, "QA could not check this: R2 needs a phone.");
    moon.answer(thread, try_again());
    moon.finishes(thread);
}

#[test]
fn could_not_check_the_words_of_the_person_go_to_build() {
    let (mut moon, thread) = unchecked(&[2]);
    moon.answer(thread, text("Add a phone preview."));
    let run = moon.agent("Write the code");
    assert_eq!(moon.problem(run, 0).sentence, "Add a phone preview.");
    moon.play();
    moon.assert_played("Write the code, Review the code, tests, Check every requirement");
    assert_could_not_check(&moon, thread, "QA could not check this: R2 needs a phone.");
}

#[test]
fn could_not_check_while_recording_does_not_stop_release() {
    let could_not = done(&[], &[(1, RequirementResult::CouldNotCheck)]);
    let (moon, thread) = Moon::played_with(vec![("Record the feature", could_not)]);
    assert_eq!(moon.state(thread), &Th::Ready);
    let checked = moon.board.requirements.values().next().unwrap();
    assert_eq!(checked.result, RequirementResult::Passed);
}

// Covers: FR-CARD-11
#[test]
fn fr_card_11_use_setup_is_an_answer_only_where_a_command_can_be_corrected() {
    let setup = ProjectSetup {
        install: command("pnpm i"),
        start: command("npm start"),
        ..Default::default()
    };
    let right = || Answer::UseSetup {
        setup: setup.clone(),
    };
    // The first time in a project, nothing runs before the person has seen the commands.
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.board
        .projects
        .get_mut(&PROJECT)
        .unwrap()
        .setup
        .approved_at = None;
    assert_eq!(next_threads(&moon.board, moon.limits), []);
    let project = Card {
        id: CardId(50),
        project: PROJECT,
        thread: None,
        session: None,
        state: CardState::Open,
        body: CardBody::Project {
            guess: ProjectSetup::default(),
            missing_git: false,
            first_commit_files: Vec::new(),
            secret_files: Vec::new(),
        },
        answer: None,
        opened_at: 0,
        closed_at: None,
        withdrawn_because: None,
    };
    let card = project.id;
    moon.board.apply(Change::Card(project));
    let answer = Answer::StartGit;
    assert!(moon.send(Event::CardAnswered { card, answer }).is_err());
    let answer = right();
    moon.ok(Event::CardAnswered { card, answer });
    let saved = &moon.board.projects[&PROJECT].setup;
    assert_eq!(&saved.install, &command("pnpm i"));
    assert_eq!(saved.approved_at, Some(moon.now));
    assert_eq!(next_threads(&moon.board, moon.limits), [thread]);

    for (error, install) in [(ErrorCode::Moon, None), (ErrorCode::E16, command("npm ci"))] {
        let (mut moon, thread) = Moon::with_thread(&SHORT);
        moon.board.projects.get_mut(&PROJECT).unwrap().setup.install = install;
        moon.until("prepare");
        moon.ok(worktree_failed(thread, error, "git failed"));
        moon.refuses(thread, &[right()]);
    }

    // The install command fails, and later the start command.
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.until("prepare");
    moon.ok(worktree_failed(thread, ErrorCode::Moon, "npm: not found"));
    assert_eq!(moon.stopped(thread).2, "npm: not found");
    moon.answer(thread, right());
    for _ in 0..2 {
        moon.until(REQUIREMENTS);
        app_does_not_start(&mut moon);
    }
    moon.played();
    moon.answer(thread, right());
    moon.finishes(thread);
    assert!(
        moon.played()
            .starts_with("prepare, Check every requirement")
    );

    let (mut moon, thread) = stuck();
    moon.refuses(thread, &[right()]);
    let (mut moon, thread) = ready();
    moon.refuses(thread, &[right()]);
    let (mut moon, thread) = Moon::played_with(vec![("Write the code", crashed()); 2]);
    moon.refuses(thread, &[right(), text("Hello"), Answer::LeaveOut]);
}

fn app_does_not_start(moon: &mut Moon) {
    let step = moon.steps(Test).last().unwrap().id;
    let event = moon.command_ended(step, "npm start", Some(1));
    moon.ok(event);
}

// Covers: SBR-17
#[test]
fn e_15_build_gets_one_try_to_make_the_app_start() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.until(REQUIREMENTS);
    app_does_not_start(&mut moon);
    moon.assert_sessions(thread, &[(Build, Se::Waiting), (Test, Se::OnHold)]);
    assert!(
        moon.steps(Build)[3].problems[0]
            .sentence
            .ends_with("1 failed")
    );
    moon.until(REQUIREMENTS);
    app_does_not_start(&mut moon);
    let shown = (ErrorCode::E15, "The app does not start.", "1 failed");
    assert_eq!(moon.stopped(thread), shown);
    moon.answer(thread, try_again());
    moon.until(REQUIREMENTS);
    app_does_not_start(&mut moon);
    assert_eq!(moon.state(thread), &Th::Waiting, "Build gets a new try");
    // Another card in between is no answer to this one.
    moon.write(vec![(REQUIREMENTS, crashed()); 2]);
    moon.play();
    assert_eq!(moon.stopped(thread).0, ErrorCode::E01);
    moon.answer(thread, try_again());
    moon.until(REQUIREMENTS);
    app_does_not_start(&mut moon);
    assert_eq!(moon.stopped(thread), shown, "only one new try");
    moon.answer(thread, try_again());
    moon.finishes(thread);
}

// Covers: SBR-15, FR-SES-04
#[test]
fn e_13_red_tests_in_release_name_the_threads_merged_meanwhile() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let other = moon.create("Monthly invoices", &SHORT);
    moon.until("update");
    moon.pause(thread);
    moon.play();
    moon.answer(other, Answer::Merge);
    moon.play();
    moon.resume(thread);
    moon.write(vec![("tests", Exit(Some(1)))]);
    let run = moon.agent("Write the code");
    assert_eq!(moon.problem(run, 1).place, "#2 Monthly invoices");
    assert_eq!(moon.session(thread, Se::OnHold).unwrap().studio, Release);
    moon.played();
    moon.play();
    moon.assert_played("Write the code, Review the code, tests, Check every requirement, update, tests, Record the feature, Write the release note, gate");
}

// Covers: FR-CTRL-04, SBR-16
#[test]
fn e_07_after_a_restart_nothing_runs_until_the_person_resumes() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let waiting = moon.create("Second", &SHORT);
    moon.limits.threads_at_once = 1;
    let run = moon.agent("Review the code");
    moon.restart();
    let reason = PauseReason::MoonWasClosed;
    let paused = Th::Paused { reason };
    assert_eq!(
        [thread, waiting].map(|thread| moon.state(thread)),
        [&paused, &paused]
    );
    assert_eq!(moon.board.agent_runs[&run].state, Run::Lost);
    moon.play();
    assert_eq!((moon.effects.len(), moon.state(thread)), (0, &paused));
    moon.played();
    moon.resume(thread);
    moon.until("tests");
    moon.assert_played("Review the code");

    // What would have gone on by itself waits for the person too.
    let by_person = PauseReason::ByPerson;
    for reason in [PauseReason::Offline, limit(0), limit(1_000_000), by_person] {
        moon.ok(Event::Pause(vec![thread], reason.clone()));
        moon.restart();
        let stays = matches!(reason, PauseReason::ByPerson) || reason == limit(1_000_000);
        let expected = if stays {
            Th::Paused { reason }
        } else {
            paused.clone()
        };
        assert_eq!(moon.state(thread), &expected);
        moon.resume(thread);
    }

    // Cards stay, except for a request of an agent that is gone, and a merge is settled.
    let (mut moon, thread, _) = asked("npm i zod");
    moon.restart();
    assert_eq!(moon.state(thread), &paused);
    assert_eq!(moon.board.open_card(thread), None);
    let (mut moon, thread) = stuck();
    moon.restart();
    assert!(matches!(moon.card(thread).body, CardBody::Stuck { .. }));
    let (mut moon, thread) = ready();
    moon.answer(thread, Answer::Merge);
    let merge = moon.effects.clone();
    moon.restart();
    assert_eq!((moon.state(thread), &moon.effects), (&Th::Merging, &merge));
}

#[test]
fn fr_mrg_01_ac2_a_base_that_moves_during_the_merge_runs_release_again() {
    let (mut moon, thread) = ready();
    let moved = MergeResult::BaseMoved { to: "main2".into() };
    moon.write(vec![("merge", Ending::Merge(moved))]);
    moon.answer(thread, Answer::Merge);
    moon.play();
    moon.assert_played("merge, update, tests, gate");
    assert_eq!(moon.state(thread), &Th::Ready);
}

#[test]
fn fr_mrg_01_ac3_moon_updates_and_tests_when_no_step_does() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.until("update");
    let release = moon.session(thread, Se::Running).unwrap().id;
    moon.restart();
    let row = moon.board.sessions.get_mut(&release).unwrap();
    row.setup.as_mut().unwrap().studio.steps.drain(..2);
    moon.board
        .step_runs
        .retain(|_, step| step.session != release);
    moon.write(vec![("gate", Gate(vec![GateBlock::BaseMoved]))]);
    moon.played();
    moon.resume(thread);
    moon.play();
    moon.assert_played("Write the release note, gate, update, tests, gate");
    assert_eq!(moon.state(thread), &Th::Ready);
}

// Covers: SBR-17, FR-ERR-01
#[test]
fn sbr_17_an_agent_that_cannot_go_on_and_a_lost_folder_have_a_way_out() {
    let reason = String::from("The API is closed.");
    let cannot = OutcomeResult::Cannot {
        reason: reason.clone(),
    };
    for result in [
        cannot,
        OutcomeResult::NeedsStudio {
            studio: Plan,
            reason,
        },
    ] {
        let (mut moon, thread) = Moon::played_with(vec![("Write the code", outcome(result))]);
        assert!(moon.stopped(thread).1.ends_with("The API is closed."));
        moon.answer(thread, try_again());
        moon.finishes(thread);
    }
    // A lost folder comes back from its branch; when the branch is gone too, Build starts over.
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    let gone = || worktree_failed(thread, ErrorCode::E17, "");
    moon.limits.agent_places = 1;
    moon.write(vec![("Split into tasks", done(&TWO_TASKS, &[]))]);
    moon.agent("Write the code");
    moon.ok(gone());
    moon.until(REQUIREMENTS);
    moon.ok(gone());
    assert!(moon.effects.contains(&Effect::RebuildWorktree(thread)));
    moon.ok(gone());
    moon.played();
    moon.answer(thread, try_again());
    moon.until("tests");
    moon.assert_played("prepare, Split into tasks, Write the code, Review the code");
}

#[test]
fn sbr_05_all_seven_studios_run_in_order_and_their_checks_send_back() {
    let (mut moon, thread) = Moon::with_thread(&ALL);
    let checks = [
        "Check requirements",
        "Check the approach",
        "Check the screens",
    ];
    let unclear = |check| (check, not_passed("This can be read in two ways."));
    moon.write(checks.map(unclear).into());
    moon.play();
    moon.answer(thread, option(0));
    moon.finishes(thread);
    assert_eq!(moon.sessions(thread), ALL.map(|studio| (studio, Se::Done)));
    let documents = "prepare, Compare what exists, Compare what exists, Write the findings, Write requirements, Check requirements, Write requirements, Check requirements, Choose the approach, Check the approach, Choose the approach, Check the approach, Draw the screens, Check the screens, Draw the screens, Check the screens, Split into tasks";
    assert!(moon.played().starts_with(documents));
}

#[test]
fn the_board_groups_threads_and_finds_the_card_for_the_shortcut() {
    let (mut moon, first) = Moon::with_thread(&SHORT);
    moon.write(vec![("Split into tasks", question("Which month?"))]);
    moon.play();
    let (second, third) = (moon.create("2", &SHORT), moon.create("3", &SHORT));
    moon.until("Write the code");
    moon.pause(second);
    let board = &moon.board;
    assert_eq!(board.needs_you(None), vec![first]);
    assert_eq!(board.working(None), vec![second, third]);
    assert_eq!(board.working(Some(ProjectId(9))), []);
    assert_eq!(board.agents_running(), 1);
    let card = moon.card(first).id;
    assert_eq!(board.primary_card(None, Some(first)), Some(card));
    assert_eq!(board.primary_card(Some(card), Some(second)), Some(card));
    assert_eq!(board.primary_card(None, None), None);
    assert_eq!(board.primary_card(None, Some(second)), None);
    moon.answer(first, option(0));
    assert_eq!(moon.board.primary_card(Some(card), Some(first)), None);
}

// Covers: SBR-03, SBR-07, FR-SES-04
#[test]
fn sbr_07_a_question_after_a_repair_reaches_the_person() {
    let (mut moon, thread) = sent_back();
    let questions = [
        ("Write the code", "Round up?"),
        ("Review the code", "Is it needed?"),
    ];
    moon.write(
        questions
            .map(|(step, asked)| (step, question(asked)))
            .into(),
    );
    for (_, asked) in questions {
        moon.play();
        assert_eq!(moon.question(thread), asked);
        moon.answer(thread, option(0));
    }
    moon.finishes(thread);
}

// Covers: SBR-03, SBR-07, FR-CARD-09
#[test]
fn sbr_07_two_requests_of_one_agent_are_both_shown() {
    for after_the_fact in [false, true] {
        let (mut moon, thread) = Moon::with_thread(&SHORT);
        let run = moon.agent("Write the code");
        if after_the_fact {
            moon.play_one();
        }
        for what in ["ci.yml", "build.rs"] {
            moon.ok(asks(run, what, after_the_fact));
        }
        for asked in ["ci.yml", "build.rs"] {
            let body = &moon.card(thread).body;
            assert!(
                matches!(body, CardBody::Allow(card) if card.what == asked),
                "{body:?}"
            );
            moon.answer(thread, Answer::DoNotAllow);
            let answered = permission(run, false, false);
            assert!(moon.effects.contains(&answered), "{after_the_fact}");
            moon.ask_again();
        }
    }
}

const TWO_TASKS: [(&str, &str); 2] = [("One", "a.ts"), ("Two", "b.ts")];

// Covers: E-04, E-05, SBR-12
#[test]
fn e_05_a_switch_also_moves_the_tasks_that_wait_for_a_place() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.limits.agent_places = 1;
    moon.write(vec![
        ("Split into tasks", done(&TWO_TASKS, &[])),
        ("Write the code", Agent(RunEnd::RateLimited { until: None })),
    ]);
    moon.play();
    moon.answer(thread, switch());
    moon.finishes(thread);
    let runs = moon.board.agent_runs.values();
    let runs = runs.filter(|run| run.task.is_some() && run.state == Run::Finished);
    let models: Vec<_> = runs.map(|run| model(&run.provider, &run.model)).collect();
    assert_eq!(models, vec![model("codex", "gpt"); 2]);
}

// Covers: FR-SES-02, FR-SES-03, SBR-17
#[test]
fn fr_ses_02_a_hook_that_refuses_one_task_waits_for_the_others() {
    for (places, code) in [(1, Some(1)), (3, Some(1)), (1, None), (3, None)] {
        let (mut moon, thread) = Moon::with_thread(&SHORT);
        moon.limits.agent_places = places;
        moon.write(vec![("Split into tasks", done(&TWO_TASKS, &[]))]);
        moon.agent("Write the code");
        moon.play_one();
        // The commit of One ends while Two still writes or waits.
        let commit = Effect::CommitWork(first_task(&moon));
        moon.pending.retain(|effect| *effect != commit);
        moon.write(vec![("commit", Exit(code))]);
        moon.end(commit).unwrap();
        // A commit that Moon had already begun still counts.
        let (run, commit) = (first_task(&moon), Some("late".into()));
        moon.ok(Event::WorkCommitted { run, commit });
        assert!(moon.effects.is_empty());
        assert_eq!(moon.state(thread), &Th::Working);
        moon.played();
        if code.is_none() {
            moon.play();
            assert_eq!(moon.stuck(thread).0, 0);
            moon.answer(thread, try_again());
            assert_eq!(moon.next().unwrap(), Effect::CommitWork(first_task(&moon)));
            continue;
        }
        moon.until("Review the code");
        moon.assert_played("Write the code, Write the code");
        let runs = moon.board.agent_runs.values();
        let written = runs.filter(|run| run.task.is_some() && run.state == Run::Finished);
        assert_eq!(written.count(), 2);
        assert_eq!(moon.last_step(Build, 1).problems[0].place, "pre-commit");
        moon.finishes(thread);
    }
}

fn first_task(moon: &Moon) -> AgentRunId {
    let mut runs = moon.board.agent_runs.values();
    runs.find(|run| run.task.is_some()).unwrap().id
}

// Covers: FR-SES-05
#[test]
fn fr_mrg_01_ac3_moon_tests_when_the_update_step_does_not() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.edit = |setup| {
        for step in &mut setup.studio.steps {
            step.run_project_tests &= step.name != "Update from main";
        }
    };
    moon.until("gate");
    moon.played();
    moon.write(vec![("gate", Gate(vec![GateBlock::TestsNotRun]))]);
    moon.finishes(thread);
    moon.assert_played("gate, update, tests, gate");
}

#[test]
fn fr_ses_05_try_again_runs_only_the_slow_command() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.edit = |setup| {
        for step in &mut setup.studio.steps {
            step.run_project_tests |= step.name == "Review the code";
        }
    };
    moon.write(vec![("tests", Exit(None))]);
    moon.play();
    moon.played();
    moon.answer(thread, try_again());
    moon.play_one();
    moon.assert_played("tests");
    moon.finishes(thread);
}

// Covers: FR-THR-06
#[test]
fn fr_mrg_04_undo_does_not_bring_back_an_old_ready_card() {
    let (mut moon, thread) = ready();
    moon.ok(Event::Delete(thread));
    moon.ok(base_moved());
    assert!(matches!(moon.state(thread), Th::Deleted { .. }));
    moon.ok(Event::UndoDelete(thread));
    assert_eq!(moon.state(thread), &Th::Waiting);
    moon.finishes(thread);
    moon.assert_played("update, tests, gate");
}

#[test]
fn a_commit_of_the_person_is_recorded_again() {
    let (mut moon, thread) = ready();
    moon.ok(Event::PersonCommitted { thread, commits: 1 });
    let current = Ending::Update(UpdateResult::AlreadyCurrent);
    moon.write(vec![("update", current)]);
    moon.finishes(thread);
    moon.assert_played("update, tests, Record the feature, gate");
    let tested = moon.last_step(Release, 0).commit_after.as_deref();
    assert_eq!(tested, Some("head"));
}

// ----- Rows with more than one start or end -----

#[test]
fn t_th_16_keep_for_later_takes_a_waiting_thread_and_stops_a_working_agent() {
    let (mut moon, thread) = Moon::with_thread(&SHORT);
    moon.ok(Event::KeepForLater(thread));
    moon.assert_sessions(thread, &[(Build, Se::Dropped)]);
    moon.ok(Event::Start(thread));
    let run = moon.agent("Write the code");
    moon.ok(Event::KeepForLater(thread));
    assert!(moon.effects.contains(&Effect::StopAgentRuns(vec![run])));
}

#[test]
fn t_th_14_wait_until_pauses_until_the_limit_is_over() {
    let (mut moon, thread) = Moon::played_with(vec![("Split into tasks", question("Which?"))]);
    let (provider, until) = (String::from("claude-code"), Some(9_000));
    let mut card = moon.card(thread).clone();
    card.body = CardBody::Limit {
        provider: provider.clone(),
        until,
        instead: None,
    };
    moon.board.apply(Change::Card(card));
    moon.answer(thread, Answer::Wait);
    let reason = PauseReason::Limit { provider, until };
    assert_eq!(moon.state(thread), &Th::Paused { reason });
    moon.now = 9_000;
    moon.ok(Event::Tick);
    assert_eq!(moon.state(thread), &Th::Waiting);
}

#[test]
fn t_th_18_undo_brings_a_question_back() {
    let (mut moon, thread) = Moon::played_with(vec![("Write the code", question("Which?"))]);
    let body = moon.card(thread).body.clone();
    moon.ok(Event::Delete(thread));
    moon.ok(Event::UndoDelete(thread));
    assert_eq!(moon.state(thread), &Th::NeedsYou);
    assert_eq!(&moon.card(thread).body, &body);
}

#[test]
fn t_st_06_a_step_is_done_when_its_requirement_is_left_out() {
    let (mut moon, thread) = stuck();
    let step = moon.last_step(Build, 2).id;
    moon.answer(thread, Answer::LeaveOut);
    assert_eq!(moon.board.step_runs[&step].state, St::Done);
}
