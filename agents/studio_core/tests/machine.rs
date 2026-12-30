//! Every row of the four transition tables, the rules and errors the machine is responsible for,
//! and random events that look for a broken rule. `Moon` plays the engine: it carries out effects,
//! and each one ends well unless a test wrote another ending into the script.

use std::path::PathBuf;

use rand::{Rng as _, SeedableRng as _, rngs::StdRng, seq::IndexedRandom as _};
use studio_core::{board::*, config::*, machine::*, model::*, outcome::*, policy::*};
use {CardAnswer as Answer, SessionState as Se, StepState as St, StudioKind::*, ThreadState as Th};

const PROJECT: ProjectId = ProjectId(1);
const MESSAGE: MessageId = MessageId(2);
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
    script: Vec<(&'static str, Ending)>,
    /// What ran, by the same names.
    log: Vec<String>,
    events: Vec<Event>,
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
        Plan => ("Write requirements", "Check requirements", "Product Manager"),
        SolutionDesign => ("Choose the approach", "Check the approach", "Architect"),
        _ => ("Draw the screens", "Check the screens", "Designer"),
    };
    let steps = match kind {
        Research => vec![
            agents("Compare what exists", "Researcher", 2, ReviewOnly, None),
            agents("Write the findings", "Product Manager", 1, WriteDocument, None),
        ],
        Plan | SolutionDesign | UiUxDesign => vec![
            agents(draft, author, 1, WriteDocument, None),
            agents(check, "Reviewer", 1, ReviewOnly, Some(draft)),
        ],
        Build => vec![
            agents("Split into tasks", "Architect", 1, SplitTasks, None),
            agents("Write the code", "Developer", 3, WriteCode, None),
            agents("Review the code", "Reviewer", 1, ReviewOnly, Some("Write the code")),
        ],
        Test => vec![
            moon_does("Run all tests", MoonTask::RunTests),
            agents("Check every requirement", "QA", 1, UseApp, Some("")),
        ],
        Release => vec![
            moon_does("Update from main", MoonTask::UpdateFromBase),
            agents("Record the feature", "QA", 1, RecordApp, None),
            agents("Write the release note", "Release Manager", 1, WriteDocument, None),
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
    outcome(OutcomeResult::NotPassed {
        problems: vec![Problem {
            place: "src/totals.ts:41".into(),
            sentence: sentence.into(),
            requirement: Some(1),
        }],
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
            words: "the total for january is wrong!!".into(),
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
        self.events.push(event_copy);
        self.take(transition);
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
        self.take(transition);
    }

    fn give_slots(&mut self) {
        for thread in next_threads(&self.board, self.limits) {
            let fresh = self.session(thread, Se::Waiting).cloned();
            if let Some(mut session) = fresh.filter(|session| session.setup.is_none()) {
                session.setup = Some(setup(session.studio));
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
                (thread, name, run(id)?.state == AgentRunState::Running)
            }
            Effect::CommitWork(id) => {
                let (thread, ..) = of_step(&run(id)?.step_run)?;
                let asks = self.board.open_card(thread).is_some_and(
                    |card| matches!(&card.body, CardBody::Allow(asked) if asked.agent_run == *id),
                );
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

    /// The effect that ends next. Nobody is asked to do what no one waits for any more.
    fn next(&mut self) -> Option<Effect> {
        self.give_slots();
        // The gate still holds a request that came while another card was open.
        let held = self.board.agent_runs.values().find(|run| {
            let session = self.board.step_runs[&run.step_run].session;
            let thread = self.board.sessions[&session].thread;
            run.state == AgentRunState::WaitingForPermission && self.state(thread) == &Th::Working
        });
        if let Some(run) = held.map(|run| run.id) {
            self.ok(asks(run, "npm i zod", false));
        }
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

    /// The runs of the steps of the last session of `studio`.
    fn steps(&self, studio: StudioKind) -> Vec<&StepRun> {
        let sessions = self.board.sessions.values();
        let session = sessions.filter(|row| row.studio == studio).last().unwrap();
        let steps = self.board.step_runs.values();
        steps.filter(|step| step.session == session.id).collect()
    }

    fn played(&mut self) -> String {
        std::mem::take(&mut self.log).join(", ")
    }

    // ----- The rules that always hold -----

    fn working(&self) -> usize {
        let threads = self.board.threads.values();
        threads.filter(|thread| thread.state == Th::Working).count()
    }

    fn check(&self, (working, running): (usize, usize)) {
        let board = &self.board;
        let event = self.events.last();
        let why = || format!("after {:?}\n{board:?}", &self.events);
        for thread in board.threads.values() {
            let cards = board.cards.values().filter(|card| {
                card.thread == Some(thread.id) && card.state == CardState::Open
            });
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
            if thread.state == Th::Working {
                assert!(self.is_busy(thread.id), "nothing runs {thread:?} {:?} {:?} {}", self.pending, self.limits, why());
            }
        }
        let allowed = matches!(
            event,
            Some(Event::CardAnswered {
                answer: Answer::Allow { .. } | Answer::DoNotAllow,
                ..
            })
        );
        let slots = self.limits.threads_at_once.max(working);
        assert!(allowed || self.working() <= slots, "SBR-10 {}", why());
        let places = self.limits.agent_places.max(running);
        assert!(board.agents_running() <= places, "SBR-11 {}", why());
        let merges = |effect: &Effect| matches!(effect, Effect::Merge { .. });
        let pressed = matches!(
            event,
            Some(Event::CardAnswered {
                answer: Answer::Merge,
                ..
            })
        );
        assert!(pressed || !self.effects.iter().any(merges), "SBR-02 {}", why());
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
                let asks = matches!(effect, Effect::StartAgentRun(run) if self.board.agent_runs[run].state == AgentRunState::WaitingForPermission);
                about == thread && (waits || asks)
            })
        });
        let queued = self.board.agent_runs.values().any(|run| {
            let session = self.board.step_runs[&run.step_run].session;
            run.state == AgentRunState::Queued && self.board.sessions[&session].thread == thread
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
            12 | 13 => Some(question("Which month?")),
            14 => Some(outcome(OutcomeResult::Cannot { reason: "No.".into() })),
            15 => Some(outcome(OutcomeResult::NeedsStudio {
                studio: Plan,
                reason: "It is unclear.".into(),
            })),
            16 => agent(RunEnd::Hung),
            17 => agent(RunEnd::RateLimited { until: None }),
            18 => agent(RunEnd::Offline),
            19 => agent(RunEnd::NeedsSignIn),
            20 => Some(done(&[("One", "a.ts"), ("Two", "a.ts"), ("Three", "b.ts")], &[])),
            21 => Some(done(&[], &[could_not])),
            _ => Some(crashed()),
        },
        (Effect::RunProjectTests(_), 10..18) => Some(Exit(Some(1))),
        (Effect::RunProjectTests(_), 18..20) => Some(Exit(None)),
        (Effect::UpdateFromBase(_), 10..16) => Some(Ending::Update(UpdateResult::Conflict {
            files: vec!["src/totals.ts".into()],
        })),
        (Effect::CheckGate(_), 10..20) => {
            use GateBlock::*;
            let blocks = [BaseMoved, TestsNotRun, TestsFailed, RequirementsOpen, RepositoryBusy];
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
        7 => Answer::AskForChange {
            text: "Bigger".into(),
            frame: None,
        },
        8 | 9 => try_again(),
        10 => Answer::TryAgain {
            model: Some(model("claude-code", "opus")),
        },
        11 => Answer::LeaveOut,
        12 => Answer::Switch {
            to: model("codex", "gpt"),
        },
        13 => Answer::Allow {
            always_in_project: true,
        },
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
            2 => {
                let reason = PauseReason::Limit {
                    provider: "codex".into(),
                    until: Some(self.now + 5),
                };
                Event::Pause(vec![thread], reason)
            }
            3..6 => Event::Resume(threads),
            6 => Event::KeepForLater(thread),
            7 => Event::Delete(thread),
            8 | 9 => Event::UndoDelete(thread),
            10 => Event::BaseMoved {
                project: PROJECT,
                to: "main2".into(),
            },
            11 => Event::PersonCommitted { thread, commits: 1 },
            12 => Event::WordsAdded {
                thread,
                message: MESSAGE,
                words: "Use euros.".into(),
            },
            13 => Event::ChangeRequested {
                thread,
                message: MESSAGE,
                words: "Bigger".into(),
                frame: None,
                route: SHORT.to_vec(),
            },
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
            19 => Event::WorktreeFailed {
                thread,
                error: pick(random, &[ErrorCode::E16, ErrorCode::E17]),
                log_tail: String::new(),
            },
            20..32 if !cards.is_empty() => Event::CardAnswered {
                card: pick(random, &cards),
                answer: random_answer(random),
            },
            kind => {
                let Some(effect) = self.next() else {
                    return;
                };
                self.pending.insert(0, effect.clone());
                match (kind, &effect) {
                    (32..36, Effect::StartAgentRun(run)) => asks(*run, "npm i zod", false),
                    (32..36, Effect::CommitWork(run)) => asks(*run, "package.json", true),
                    (36, Effect::StartAgentRun(run)) => {
                        let step = self.board.agent_runs[run].step_run;
                        self.command_ended(step, "npm start", None)
                    }
                    _ => {
                        self.pending.remove(0);
                        let ending = random_ending(random, &effect);
                        let name = self.about(&effect).map(|(_, name, _)| name);
                        let names = ["tests", "update", "gate", "merge"];
                        let name = names.into_iter().find(|known| Some(*known) == name.as_deref());
                        // Only the names of commands are fixed; an agent's step is sent directly.
                        let result = match (effect, ending, name) {
                            (Effect::StartAgentRun(run), Some(Agent(end)), _) => {
                                self.send(ended(run, end))
                            }
                            (effect, Some(ending), Some(name)) => {
                                self.script = vec![(name, ending)];
                                self.end(effect)
                            }
                            (effect, ..) => self.end(effect),
                        };
                        assert!(result.is_ok(), "{result:?} {:?}", self.events);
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
        self.board.projects.get_mut(&PROJECT).unwrap().setup.approved_at = Some(0);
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
                    CardBody::Allow(_) => Answer::Allow {
                        always_in_project: false,
                    },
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
    let sequences = std::env::var("SEEDS").map_or(10_000, |seeds| seeds.parse().unwrap());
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
    if seed % 10 == 0 {
        moon.finish_everything();
    }
}
