//! Boards made by hand, for the tests of the screens.
//!
//! All four are one project at different moments: [`sent`] right after a list was sent,
//! [`question`] while an agent asks, [`ready`] with a thread waiting to be merged, and [`stuck`]
//! after a check failed twice.

use std::path::PathBuf;

use studio_core::{
    board::Board,
    config::{MainAgentSetup, Setup},
    model::*,
    outcome::{Outcome, OutcomeResult},
};

pub const PROJECT: ProjectId = ProjectId(1);
pub const REMINDER: ThreadId = ThreadId(1);
pub const TOTALS: ThreadId = ThreadId(2);
pub const INVOICES: ThreadId = ThreadId(3);
pub const CALENDAR: ThreadId = ThreadId(4);
pub const CSV: ThreadId = ThreadId(5);
pub const QUESTION: CardId = CardId(1);
pub const READY: CardId = CardId(2);
pub const STUCK: CardId = CardId(3);

/// 2026-12-01T12:00:00Z, far enough from midnight that "today" holds in every time zone near it.
pub const NOW: Millis = 1_796_126_400_000;

const MINUTE: Millis = 60_000;
const CLAUDE: &str = "claude-code";
const CODEX: &str = "codex";

const LIST: &str = "For this week:\n\
    1. Remind me when I forget to stop the timer\n\
    2. Show hours and amount per client for each month\n\
    3. Make a PDF invoice per client from those hours. Round time up to 15 minutes\n\
    4. Would it be worth importing meetings from my calendar?\n\
    5. Maybe a CSV file for my accountant one day";

const REPLY: &str = "I started four threads and saved the accountant\u{2019}s file for later. \
    Three requests are clear, so they start in Plan. The calendar is still a question, so \
    Research looks into it first.";

pub fn setup() -> Setup {
    Setup {
        studios: Vec::new(),
        agents: Vec::new(),
        main_agent: MainAgentSetup {
            models: vec![
                ModelChoice {
                    provider: "claude-code".into(),
                    model: "claude-opus-5-6".into(),
                },
                ModelChoice {
                    provider: "codex".into(),
                    model: "gpt-6.3-astra".into(),
                },
            ],
            threads_at_once: 4,
            switch_model_at_limit: true,
            project_rules: Vec::new(),
        },
    }
}

/// A project that has never had a message.
pub fn empty() -> Board {
    let mut board = Board::default();
    board.projects.insert(
        PROJECT,
        Project {
            id: PROJECT,
            root: PathBuf::from("/work/Time Tracker"),
            app_dir: PathBuf::new(),
            next_thread_number: 1,
            next_requirement_number: 1,
            setup: ProjectSetup::default(),
        },
    );
    board
}

pub fn message(board: &mut Board, from: MessageFrom, text: &str) -> MessageId {
    let id = MessageId(board.messages.keys().last().map_or(1, |id| id.0 + 1));
    board.messages.insert(
        id,
        Message {
            id,
            project: PROJECT,
            thread: None,
            from,
            text: text.into(),
            attachments: Vec::new(),
            at: NOW - 40 * MINUTE + id.0 * 1_000,
            state: MessageState::Handled,
            created_threads: Vec::new(),
            card: None,
        },
    );
    id
}

fn thread(
    board: &mut Board,
    id: ThreadId,
    number: i64,
    name: &str,
    state: ThreadState,
    route: &[StudioKind],
) {
    let reason = if route.first() == Some(&StudioKind::Research) {
        "It is still a question, so it starts in Research."
    } else {
        "The request is clear, so it starts in Plan."
    };
    let left_out = if route.first() == Some(&StudioKind::Research) {
        Vec::new()
    } else {
        vec![LeftOutStudio {
            studio: StudioKind::Research,
            reason: "the request is clear".into(),
            by_person: false,
        }]
    };
    board.threads.insert(
        id,
        Thread {
            id,
            project: PROJECT,
            number,
            name: name.into(),
            state,
            route: route.to_vec(),
            route_reason: reason.into(),
            left_out,
            branch: None,
            base_commit: None,
            worktree: None,
            version: 1,
            created_at: NOW - 40 * MINUTE + id.0,
            updated_at: NOW - 5 * MINUTE,
        },
    );
}

/// Where a session is: how long ago it began, and for a finished one how long it took.
enum At {
    Running(i64),
    Waits(i64),
    Done(i64, i64, &'static str),
}

fn session(board: &mut Board, thread: ThreadId, studio: StudioKind, at: At) -> SessionId {
    let id = SessionId(board.sessions.len() as i64 + 1);
    let (state, minutes, ran, summary) = match at {
        At::Running(minutes) => (SessionState::Running, minutes, None, None),
        At::Waits(minutes) => (SessionState::NeedsYou, minutes, None, None),
        At::Done(minutes, ran, summary) => (SessionState::Done, minutes, Some(ran), Some(summary)),
    };
    let started = NOW - minutes * MINUTE;
    board.sessions.insert(
        id,
        Session {
            id,
            thread,
            version: 1,
            studio,
            state,
            setup: None,
            reads: Vec::new(),
            times_reopened: 0,
            summary: summary.map(Into::into),
            started_at: Some(started),
            ended_at: ran.map(|ran| started + ran * MINUTE),
        },
    );
    id
}

/// One agent's part of a session. An empty `said` is a run that is still going, shown by its task.
fn run(board: &mut Board, session: SessionId, agent: &str, provider: &str, said: &str, task: &str) {
    let id = board.agent_runs.len() as i64 + 1;
    board.step_runs.insert(
        StepRunId(id),
        StepRun {
            id: StepRunId(id),
            session,
            step: 0,
            attempt: 1,
            state: StepState::Running,
            times_sent_back: 0,
            problems: Vec::new(),
            command: None,
            commit_after: None,
        },
    );
    board.agent_runs.insert(
        AgentRunId(id),
        AgentRun {
            id: AgentRunId(id),
            step_run: StepRunId(id),
            agent: agent.into(),
            provider: provider.into(),
            model: String::new(),
            task: (!task.is_empty()).then(|| TaskAssignment {
                title: task.into(),
                files: Vec::new(),
            }),
            state: if said.is_empty() {
                AgentRunState::Running
            } else {
                AgentRunState::Finished
            },
            outcome: (!said.is_empty()).then(|| Outcome {
                result: OutcomeResult::Done {
                    document: None,
                    requirements: Vec::new(),
                    tasks: Vec::new(),
                    checks: Vec::new(),
                },
                summary: said.into(),
                files: Vec::new(),
            }),
            native_session: None,
            tokens_in: None,
            tokens_out: None,
            started_at: Some(NOW - 5 * MINUTE),
            ended_at: None,
        },
    );
}

fn card(
    board: &mut Board,
    id: CardId,
    thread: ThreadId,
    body: CardBody,
    answer: Option<CardAnswer>,
) {
    let answered = answer.is_some();
    board.cards.insert(
        id,
        Card {
            id,
            project: PROJECT,
            thread: Some(thread),
            session: None,
            state: if answered {
                CardState::Answered
            } else {
                CardState::Open
            },
            body,
            answer,
            opened_at: NOW - 3 * MINUTE + id.0,
            closed_at: answered.then_some(NOW - 2 * MINUTE),
            withdrawn_because: None,
        },
    );
    let message = message(board, MessageFrom::Moon, "");
    if let Some(message) = board.messages.get_mut(&message) {
        message.card = Some(id);
    }
}

fn question_body() -> CardBody {
    CardBody::Question {
        question: "How should an invoice round time?".into(),
        options: vec![
            CardOption {
                label: "Round the day".into(),
                consequence: "20, 10 and 35 minutes become 75.".into(),
                recommended: true,
            },
            CardOption {
                label: "Round every entry".into(),
                consequence: "The same three entries become 90.".into(),
                recommended: false,
            },
        ],
    }
}

fn ready_body() -> CardBody {
    CardBody::Ready(ReadyCard {
        commit: "9ab2c4d".into(),
        base: "main".into(),
        files_changed: 3,
        requirements_passed: 2,
        requirements_total: 2,
        older_checks_passed: 7,
        recording: Some(RecordingId(1)),
        warnings: Vec::new(),
        merge_problem: None,
    })
}

use StudioKind::{Build, Plan, Release, Research, SolutionDesign, Test, UiUxDesign};

const SHORT: &[StudioKind] = &[Plan, UiUxDesign, Build, Test, Release];
const DESIGNED: &[StudioKind] = &[Plan, SolutionDesign, UiUxDesign, Build, Test, Release];
const EXPLORED: &[StudioKind] = &[
    Research,
    Plan,
    SolutionDesign,
    UiUxDesign,
    Build,
    Test,
    Release,
];

fn with_list(states: [ThreadState; 4]) -> Board {
    let mut board = empty();
    let [reminder, totals, invoices, calendar] = states;
    thread(
        &mut board,
        REMINDER,
        5,
        "Long timer reminder",
        reminder,
        SHORT,
    );
    thread(&mut board, TOTALS, 6, "Monthly totals", totals, SHORT);
    thread(
        &mut board,
        INVOICES,
        7,
        "Monthly invoices",
        invoices,
        DESIGNED,
    );
    thread(
        &mut board,
        CALENDAR,
        8,
        "Import from calendar",
        calendar,
        EXPLORED,
    );
    thread(
        &mut board,
        CSV,
        9,
        "CSV for the accountant",
        ThreadState::Later {
            reason: LaterReason::SavedByRequest,
        },
        SHORT,
    );
    message(&mut board, MessageFrom::Person, LIST);
    let reply = message(&mut board, MessageFrom::MainAgent, REPLY);
    if let Some(reply) = board.messages.get_mut(&reply) {
        reply.created_threads = vec![REMINDER, TOTALS, INVOICES, CALENDAR, CSV];
    }
    let research = session(&mut board, CALENDAR, Research, At::Running(4));
    let task = "Read how calendars export meetings";
    run(&mut board, research, "Researcher", CLAUDE, "", task);
    board
}

/// Board A2: the list was just sent and four threads started.
pub fn sent() -> Board {
    let mut board = with_list([
        ThreadState::Working,
        ThreadState::Working,
        ThreadState::Working,
        ThreadState::Working,
    ]);
    for thread in [REMINDER, TOTALS, INVOICES] {
        let plan = session(&mut board, thread, Plan, At::Running(2));
        let task = "Write the requirements";
        run(&mut board, plan, "Product Manager", CLAUDE, "", task);
    }
    board
}

fn waiting_for_person() -> Board {
    let mut board = with_list([
        ThreadState::Ready,
        ThreadState::Working,
        ThreadState::NeedsYou,
        ThreadState::Working,
    ]);
    let checked = "2 requirements, each with a check";
    session(&mut board, TOTALS, Plan, At::Done(30, 12, checked));
    let design = session(&mut board, TOTALS, UiUxDesign, At::Running(6));
    run(
        &mut board,
        design,
        "Designer",
        CLAUDE,
        "",
        "Draw the month screen",
    );
    let plan = session(&mut board, INVOICES, Plan, At::Waits(20));
    let wrote = "Wrote 6 requirements, each with a check.";
    run(&mut board, plan, "Product Manager", CLAUDE, wrote, "");
    let asked = "R12 can be read in two ways: round each entry, or round the day.";
    run(&mut board, plan, "Reviewer", CODEX, asked, "");
    board
}

/// Board A4: a question about invoices waits, and so does the reminder.
pub fn question() -> Board {
    let mut board = waiting_for_person();
    card(&mut board, QUESTION, INVOICES, question_body(), None);
    card(&mut board, READY, REMINDER, ready_body(), None);
    board
}

/// Board A6: the reminder went through every Studio and can be merged.
pub fn ready() -> Board {
    let mut board = question();
    for (studio, at) in [
        (Plan, At::Done(70, 12, "2 requirements, each with a check")),
        (UiUxDesign, At::Done(55, 8, "1 screen")),
        (Build, At::Done(45, 16, "Added the reminder")),
        (Test, At::Done(25, 9, "Both requirements tried")),
        (Release, At::Waits(4)),
    ] {
        session(&mut board, REMINDER, studio, at);
    }
    board
}

/// Board S2: a check on the monthly totals failed twice, and invoices are being built.
pub fn stuck() -> Board {
    let mut board = with_list([
        ThreadState::Done {
            at: NOW - 10 * MINUTE,
        },
        ThreadState::NeedsYou,
        ThreadState::Working,
        ThreadState::Working,
    ]);
    card(
        &mut board,
        QUESTION,
        INVOICES,
        question_body(),
        Some(CardAnswer::Option { index: 0 }),
    );
    card(
        &mut board,
        READY,
        REMINDER,
        ready_body(),
        Some(CardAnswer::Merge),
    );
    card(
        &mut board,
        STUCK,
        TOTALS,
        CardBody::Stuck {
            step: "Try it in the app".into(),
            requirement: Some(RequirementId(11)),
            times: 2,
            problem: "After going back one month, the amounts stay the same.".into(),
            stronger_model: None,
        },
        None,
    );
    for (studio, at) in [
        (Plan, At::Done(60, 12, "2 requirements, each with a check")),
        (UiUxDesign, At::Done(47, 20, "1 screen")),
        (Build, At::Done(26, 16, "Fixed what Test sent back")),
    ] {
        session(&mut board, TOTALS, studio, at);
    }
    let test = session(&mut board, TOTALS, Test, At::Waits(9));
    run(&mut board, test, "QA", CLAUDE, "Ran npm test: passed.", "");
    let failed = "R11 failed again: the amounts still stay the same.";
    run(&mut board, test, "QA", CLAUDE, failed, "");
    let build = session(&mut board, INVOICES, Build, At::Running(6));
    for (agent, provider, task) in [
        ("Developer 1", CODEX, "PDF export"),
        ("Developer 2", CLAUDE, "Keep the old rate on old invoices"),
        ("Developer 3", CODEX, "Empty month and offline check"),
    ] {
        run(&mut board, build, agent, provider, "", task);
    }
    board
}
