use std::{fs, path::PathBuf};

use anyhow::Result;
use serde_json::json;
use sqlez::connection::Connection;
use studio_core::{
    board::{Board, Change},
    config::{SessionSetup, StepAction, StepSetup, StudioSetup, WhenFinished},
    model::*,
    outcome::{Outcome, OutcomeResult, Problem},
    sqlite_store::SqliteStore,
    store::{Layout, RequirementDraft, Store},
};

const PROJECT: ProjectId = ProjectId(1);
const THREAD: ThreadId = ThreadId(2);

struct Studio {
    directory: tempfile::TempDir,
    layout: Layout,
}

impl Studio {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let layout = Layout::new(directory.path(), directory.path());
        Ok(Self { directory, layout })
    }

    fn open(&self) -> Result<SqliteStore> {
        SqliteStore::open(&self.layout)
    }

    fn raw(&self) -> Result<Connection> {
        Connection::open_file(&self.layout.database().to_string_lossy())
    }

    /// The first column of every row, for tables that `Store` cannot read back.
    fn rows(&self, sql: &str) -> Result<Vec<String>> {
        self.raw()?.select::<String>(sql)?()
    }
}

fn command(text: &str) -> ProjectCommand {
    ProjectCommand {
        command: text.into(),
        fingerprint: "abc".into(),
    }
}

fn command_result() -> CommandResult {
    CommandResult {
        command: "npm test".into(),
        commit: "c0ffee".into(),
        exit_code: Some(1),
        output_tail: "1 failed".into(),
        duration_ms: 1200,
    }
}

fn project() -> Project {
    Project {
        id: PROJECT,
        root: PathBuf::from("/work/shop"),
        app_dir: PathBuf::from("web"),
        next_thread_number: 2,
        next_requirement_number: 1,
        setup: ProjectSetup {
            base_branch: Some("main".into()),
            test: Some(command("npm test")),
            copied_files: vec![".env".into()],
            rules: vec!["Keep it small.".into()],
            approved_at: Some(5),
            ..ProjectSetup::default()
        },
    }
}

fn thread(id: ThreadId, number: i64, state: ThreadState) -> Thread {
    Thread {
        id,
        project: PROJECT,
        number,
        name: "Fix January total".into(),
        state,
        route: vec![StudioKind::Build, StudioKind::Test],
        route_reason: "It is a bug.".into(),
        left_out: vec![LeftOutStudio {
            studio: StudioKind::Plan,
            reason: "Small fix.".into(),
            by_person: true,
        }],
        branch: Some("moon/01-fix-january-total".into()),
        base_commit: Some("abc123".into()),
        worktree: Some("/work/trees/01".into()),
        version: 1,
        created_at: 10,
        updated_at: 11,
    }
}

fn session(id: i64, thread: ThreadId) -> Session {
    Session {
        id: SessionId(id),
        thread,
        version: 1,
        studio: StudioKind::Build,
        state: SessionState::Running,
        setup: Some(SessionSetup {
            studio: StudioSetup {
                kind: StudioKind::Build,
                purpose: "Write the code.".into(),
                when_to_use: "Always.".into(),
                rules: vec![],
                steps: vec![StepSetup {
                    name: "Write the code".into(),
                    action: StepAction::Agents {
                        agent: "Developer".into(),
                        copies: 1,
                        instruction: "Fix it.".into(),
                        does: studio_core::config::AgentWork::WriteCode,
                    },
                    check: None,
                    run_project_tests: true,
                }],
                when_finished: WhenFinished::GoOn,
            },
            agents: vec![],
            project_rules: vec!["Keep it small.".into()],
        }),
        reads: vec![ArtifactVersionId(8)],
        times_reopened: 1,
        summary: Some("Fixed.".into()),
        started_at: Some(12),
        ended_at: Some(13),
    }
}

fn step_run(id: i64, session: i64) -> StepRun {
    StepRun {
        id: StepRunId(id),
        session: SessionId(session),
        step: 0,
        attempt: 2,
        state: StepState::SentBack,
        times_sent_back: 1,
        problems: vec![Problem {
            place: "src/totals.ts:41".into(),
            sentence: "The last day is left out.".into(),
            requirement: Some(1),
        }],
        command: Some(command_result()),
        commit_after: Some("def456".into()),
    }
}

fn agent_run(id: i64, step_run: i64) -> AgentRun {
    AgentRun {
        id: AgentRunId(id),
        step_run: StepRunId(step_run),
        agent: "Developer".into(),
        provider: "claude-code".into(),
        model: "sonnet".into(),
        task: Some(TaskAssignment {
            title: "Fix the total".into(),
            files: vec!["src/totals.ts".into()],
        }),
        state: AgentRunState::WaitingForPermission,
        outcome: Some(Outcome {
            summary: "Fixed.".into(),
            files: vec!["src/totals.ts".into()],
            result: OutcomeResult::Done {
                document: None,
                requirements: vec![],
                tasks: vec![],
                checks: vec![],
            },
        }),
        native_session: Some("cli-7".into()),
        tokens_in: Some(100),
        tokens_out: Some(20),
        started_at: Some(14),
        ended_at: Some(15),
    }
}

fn card(id: i64, thread: Option<ThreadId>, state: CardState) -> Card {
    Card {
        id: CardId(id),
        project: PROJECT,
        thread,
        session: thread.map(|_| SessionId(3)),
        state,
        body: CardBody::Question {
            question: "Which month?".into(),
            options: vec![CardOption {
                label: "January".into(),
                consequence: "Only January changes.".into(),
                recommended: true,
            }],
        },
        answer: Some(CardAnswer::Option { index: 0 }),
        opened_at: 16,
        closed_at: Some(17),
        withdrawn_because: Some("No longer needed.".into()),
    }
}

fn artifact(id: i64, number: i64, content: &str) -> ArtifactVersion {
    ArtifactVersion {
        id: ArtifactVersionId(id),
        thread: THREAD,
        thread_version: 1,
        file: ArtifactFile::Prd,
        number,
        author: "You".into(),
        content: content.into(),
        saved_at: 18,
    }
}

fn requirement(id: i64) -> Requirement {
    Requirement {
        id: RequirementId(id),
        thread: THREAD,
        thread_version: 1,
        number: 1,
        sentence: "The total has every day.".into(),
        check: "Open January.".into(),
        result: RequirementResult::Failed,
        evidence: vec![Evidence::RecordingPart {
            recording: RecordingId(11),
            part: 2,
        }],
    }
}

fn message(id: i64, text: &str) -> Message {
    Message {
        id: MessageId(id),
        project: PROJECT,
        thread: Some(THREAD),
        from: MessageFrom::MainAgent,
        text: text.into(),
        attachments: vec!["/tmp/shot.png".into()],
        at: id,
        state: MessageState::Pending,
        created_threads: vec![THREAD],
        card: Some(CardId(7)),
    }
}

/// One project with one thread that has one row of every kind the board holds.
fn board_changes() -> Vec<Change> {
    vec![
        Change::Project(project()),
        Change::Thread(thread(THREAD, 1, ThreadState::NeedsYou)),
        Change::Session(session(3, THREAD)),
        Change::StepRun(step_run(4, 3)),
        Change::AgentRun(agent_run(5, 4)),
        Change::Card(card(7, Some(THREAD), CardState::Open)),
        Change::Requirement(requirement(9)),
        // What the person typed comes back byte for byte.
        Change::Message(message(10, "\"Sửa\" tổng\n\0tháng 1 🌙 {\"a\":null}")),
    ]
}

fn board() -> Board {
    let mut board = Board::default();
    for change in board_changes() {
        match change {
            Change::Project(row) => drop(board.projects.insert(row.id, row)),
            Change::Thread(row) => drop(board.threads.insert(row.id, row)),
            Change::Session(row) => drop(board.sessions.insert(row.id, row)),
            Change::StepRun(row) => drop(board.step_runs.insert(row.id, row)),
            Change::AgentRun(row) => drop(board.agent_runs.insert(row.id, row)),
            Change::Card(row) => drop(board.cards.insert(row.id, row)),
            Change::Requirement(row) => drop(board.requirements.insert(row.id, row)),
            Change::Message(row) => drop(board.messages.insert(row.id, row)),
            _ => {}
        }
    }
    board
}

// Covers: SBR-16
#[test]
fn fr_chat_10_ac2_reopening_restores_the_chat_and_the_open_card() -> Result<()> {
    let studio = Studio::new()?;
    studio.open()?.commit(&board_changes())?;

    let store = studio.open()?;
    assert_eq!(store.load()?, board());
    assert_eq!(store.highest_id()?, 10);
    Ok(())
}

#[test]
fn sbr_16_rows_outside_the_board_survive_reopening() -> Result<()> {
    let studio = Studio::new()?;
    let store = studio.open()?;
    store.commit(&board_changes())?;
    store.commit(&[
        Change::ThreadWords(ThreadWords {
            thread: THREAD,
            version: 1,
            message: MessageId(10),
            text: "Fix January.".into(),
            frame: Some("/tmp/frame.jpg".into()),
        }),
        Change::ArtifactVersion(artifact(8, 1, "# PRD")),
        Change::Recording(Recording {
            id: RecordingId(11),
            thread: THREAD,
            thread_version: 1,
            commit: "c0ffee".into(),
            duration_ms: 3000,
            bytes: 4096,
            created_at: 19,
        }),
        Change::ThreadVersion(ThreadVersion {
            thread: THREAD,
            version: 1,
            merge_commit: Some("m1".into()),
            merged_at: Some(20),
            after_merge: Some(command_result()),
        }),
        Change::MergeStarted(MergeJournal {
            thread: THREAD,
            base_branch: "main".into(),
            old_base: "abc123".into(),
            merge_commit: "m1".into(),
            checkout: Some("/work/shop".into()),
            started_at: 21,
        }),
        Change::CommandApproved {
            project: PROJECT,
            command: command("npm ci"),
            at: 22,
        },
        Change::Override {
            field: "/agents/Reviewer/rules".into(),
            value: Some(json!(["Be brief."])),
        },
        Change::SetupChange(SetupChangeRow {
            id: 12,
            message: Some(MessageId(10)),
            fields: vec![ChangedField {
                field: "/main_agent/threads_at_once".into(),
                old: Some(json!(2)),
                new: json!(3),
            }],
            undone: true,
            at: 23,
        }),
    ])?;
    drop(store);

    let store = studio.open()?;
    assert_eq!(
        store.artifact_versions(THREAD)?,
        vec![artifact(8, 1, "# PRD")]
    );
    assert_eq!(store.highest_id()?, 12);
    for (sql, expected) in [
        (
            "SELECT json_array(thread_id, version, message_id, text, frame) FROM thread_words",
            r#"[2,1,10,"Fix January.","/tmp/frame.jpg"]"#,
        ),
        (
            "SELECT json_array(id, thread_id, thread_version, commit_id, duration_ms, bytes, created_at) FROM recordings",
            r#"[11,2,1,"c0ffee",3000,4096,19]"#,
        ),
        (
            "SELECT json_array(thread_id, version, merge_commit, merged_at, json(after_merge_json)) FROM thread_versions",
            r#"[2,1,"m1",20,{"command":"npm test","commit":"c0ffee","exit_code":1,"output_tail":"1 failed","duration_ms":1200}]"#,
        ),
        (
            "SELECT json_array(thread_id, base_branch, old_base, merge_commit, checkout, started_at) FROM merge_journal",
            r#"[2,"main","abc123","m1","/work/shop",21]"#,
        ),
        (
            "SELECT json_array(project_id, command, fingerprint, approved_at) FROM approved_commands",
            r#"[1,"npm ci","abc",22]"#,
        ),
        (
            "SELECT json_array(field, json(value_json)) FROM overrides",
            r#"["/agents/Reviewer/rules",["Be brief."]]"#,
        ),
        (
            "SELECT json_array(id, message_id, json(fields_json), undone, at) FROM setup_changes",
            r#"[12,10,[{"field":"/main_agent/threads_at_once","old":2,"new":3}],1,23]"#,
        ),
    ] {
        assert_eq!(studio.rows(sql)?, vec![expected], "{sql}");
    }

    store.commit(&[
        Change::MergeFinished(THREAD),
        Change::Override {
            field: "/agents/Reviewer/rules".into(),
            value: None,
        },
    ])?;
    assert!(
        studio
            .rows("SELECT old_base FROM merge_journal")?
            .is_empty()
    );
    assert!(studio.rows("SELECT field FROM overrides")?.is_empty());
    Ok(())
}

#[test]
fn sbr_16_rewriting_a_row_keeps_what_it_owns() -> Result<()> {
    let studio = Studio::new()?;
    let store = studio.open()?;
    store.commit(&board_changes())?;
    let renamed = Thread {
        name: "Fix totals".into(),
        branch: None,
        ..thread(THREAD, 1, ThreadState::Ready)
    };
    store.commit(&[Change::Project(project()), Change::Thread(renamed.clone())])?;

    let mut expected = board();
    expected.threads.insert(THREAD, renamed);
    assert_eq!(store.load()?, expected);
    Ok(())
}

// Covers: SBR-20
#[test]
fn sbr_19_numbers_given_out_and_the_persons_words_stay() -> Result<()> {
    let studio = Studio::new()?;
    let store = studio.open()?;
    let words = |text: &str| {
        Change::ThreadWords(ThreadWords {
            thread: THREAD,
            version: 1,
            message: MessageId(10),
            text: text.into(),
            frame: None,
        })
    };
    store.commit(&board_changes())?;
    store.commit(&[words("Fix January.")])?;
    store.commit(&[
        words("Fix the January total."),
        Change::Project(Project {
            next_thread_number: 1,
            ..project()
        }),
    ])?;

    assert_eq!(
        studio.rows("SELECT text FROM thread_words")?,
        vec!["Fix January."]
    );
    assert_eq!(store.load()?.projects[&PROJECT].next_thread_number, 2);
    Ok(())
}

#[test]
fn sbr_16_a_done_thread_is_read_only_when_it_is_opened() -> Result<()> {
    let studio = Studio::new()?;
    let store = studio.open()?;
    store.commit(&board_changes())?;
    let done = thread(THREAD, 1, ThreadState::Done { at: 30 });
    store.commit(&[
        Change::Thread(done.clone()),
        Change::Card(card(20, None, CardState::Open)),
    ])?;

    let board = store.load()?;
    assert_eq!(board.threads[&THREAD], done);
    assert!(board.sessions.is_empty() && board.step_runs.is_empty());
    assert!(board.agent_runs.is_empty() && board.requirements.is_empty());
    assert_eq!(
        board.cards.keys().copied().collect::<Vec<_>>(),
        [CardId(20)]
    );

    let mut expected = self::board();
    expected.projects.clear();
    expected.threads.insert(THREAD, done);
    assert_eq!(store.finished_thread(THREAD)?, expected);
    assert!(store.finished_thread(ThreadId(99)).is_err());
    Ok(())
}

#[test]
fn fr_chat_10_ac1_each_project_keeps_its_own_latest_messages() -> Result<()> {
    let studio = Studio::new()?;
    let store = studio.open()?;
    let other = Project {
        id: ProjectId(500),
        root: "/work/other".into(),
        ..project()
    };
    let in_other = Message {
        project: other.id,
        thread: None,
        ..message(900, "Other project")
    };
    let mut changes = board_changes();
    changes.extend((101..=350).map(|id| Change::Message(message(id, "hello"))));
    changes.push(Change::Project(other.clone()));
    changes.push(Change::Message(in_other.clone()));
    store.commit(&changes)?;

    let board = store.load()?;
    // 250 new ones and the one from `board_changes` in the first project, one in the other.
    assert_eq!(board.messages.len(), 201);
    assert_eq!(board.messages[&in_other.id], in_other);
    assert!(!board.messages.contains_key(&MessageId(150)));
    assert!(board.messages.contains_key(&MessageId(151)));

    let older = store.messages_before(PROJECT, MessageId(151), 3)?;
    assert_eq!(
        older,
        [148, 149, 150].map(|id| message(id, "hello")).to_vec()
    );
    assert!(store.messages_before(other.id, in_other.id, 3)?.is_empty());
    Ok(())
}

// Covers: SBR-19
#[test]
fn ids_are_not_reused_after_delete() -> Result<()> {
    let studio = Studio::new()?;
    let store = studio.open()?;
    assert_eq!(store.highest_id()?, 0);
    store.commit(&board_changes())?;
    let newest = ThreadId(40);
    store.commit(&[Change::Thread(thread(newest, 2, ThreadState::Waiting))])?;
    store.commit(&[Change::RemoveThread(newest), Change::RemoveThread(THREAD)])?;
    drop(store);

    let store = studio.open()?;
    assert_eq!(store.highest_id()?, 40);
    let board = store.load()?;
    assert!(board.threads.is_empty() && board.sessions.is_empty() && board.cards.is_empty());
    assert!(board.agent_runs.is_empty() && board.requirements.is_empty());
    // What was typed in a removed thread stays in the project's chat.
    assert_eq!(board.messages[&MessageId(10)].thread, None);
    Ok(())
}

#[test]
fn sbr_16_a_failed_commit_leaves_nothing_behind() -> Result<()> {
    let studio = Studio::new()?;
    let store = studio.open()?;
    store.commit(&board_changes())?;

    let orphan = Change::Session(session(31, ThreadId(99)));
    let error = store
        .commit(&[Change::Message(message(30, "lost")), orphan])
        .unwrap_err();
    assert!(error.to_string().starts_with("Moon could not save"));
    assert_eq!(store.load()?, board());
    assert_eq!(store.highest_id()?, 10);

    store.commit(&[Change::Message(message(32, "kept"))])?;
    drop(store);
    assert!(studio.open()?.load()?.messages.contains_key(&MessageId(32)));
    Ok(())
}

#[test]
fn sbr_19_saving_a_prd_numbers_its_requirements() -> Result<()> {
    let studio = Studio::new()?;
    let store = studio.open()?;
    store.commit(&[
        Change::Project(project()),
        Change::Thread(thread(THREAD, 1, ThreadState::Working)),
    ])?;
    let draft = |number, sentence: &str| RequirementDraft {
        number,
        sentence: sentence.into(),
        check: "Look.".into(),
    };

    let (saved, first) = store.save_prd(
        artifact(8, 1, "{R:1} and {R:2}"),
        &[draft(None, "One."), draft(Some(7), "Two.")],
    )?;
    assert_eq!(saved.content, "R1 and R2");
    let (saved, second) = store.save_prd(
        artifact(20, 2, "{R:1}, {R:2}"),
        &[draft(Some(2), "Two, reworded."), draft(None, "Three.")],
    )?;
    assert_eq!(saved.content, "R2, R3");
    assert_eq!(second[0].id, first[1].id);
    assert_eq!(store.artifact_versions(THREAD)?[1], saved);

    let board = store.load()?;
    assert_eq!(board.requirements.len(), 3);
    assert_eq!(board.requirements[&second[0].id], second[0]);
    assert_eq!(board.projects[&PROJECT].next_requirement_number, 4);
    assert_eq!(store.highest_id()?, second[1].id.0);
    Ok(())
}

fn assert_refused(studio: &Studio, sentence: &str) -> Result<()> {
    let before = fs::read(studio.layout.database())?;
    let error = studio.open().unwrap_err();
    assert!(error.to_string().contains(sentence), "{error:#}");
    assert_eq!(fs::read(studio.layout.database())?, before);
    Ok(())
}

#[test]
fn refuses_a_damaged_database() -> Result<()> {
    let studio = Studio::new()?;
    fs::create_dir_all(&studio.layout.root)?;
    fs::write(
        studio.layout.database(),
        "this is not a database".repeat(400),
    )?;
    assert_refused(&studio, "could not open")?;

    fs::remove_file(studio.layout.database())?;
    studio.open()?.commit(&board_changes())?;
    let mut bytes = fs::read(studio.layout.database())?;
    bytes[4096..].fill(0xa5);
    fs::write(studio.layout.database(), bytes)?;
    assert_refused(&studio, "could not open")
}

#[test]
fn refuses_a_newer_database() -> Result<()> {
    let studio = Studio::new()?;
    studio.open()?;
    studio.raw()?.exec("PRAGMA user_version = 2")?()?;
    assert_refused(&studio, "newer version of Moon")
}

#[test]
fn refuses_another_programs_database() -> Result<()> {
    let studio = Studio::new()?;
    fs::create_dir_all(&studio.layout.root)?;
    studio.raw()?.exec("CREATE TABLE notes (text TEXT)")?()?;
    assert_refused(&studio, "could not open")
}

/// Running out of disk is played by a second process of this test binary that may not write past a
/// file size, and being killed by one that aborts right after `commit` returns.
#[cfg(unix)]
mod other_process {
    use super::*;
    use std::process::Command;

    const DIRECTORY: &str = "STUDIO_TEST_DIRECTORY";

    fn run(test: &str, studio: &Studio, file_size_limit: &str) -> Result<std::process::Output> {
        let script = format!(
            "trap '' XFSZ; ulimit -f {file_size_limit}; exec \"$0\" --exact {test} --ignored --nocapture"
        );
        Ok(Command::new("sh")
            .arg("-c")
            .arg(script)
            .arg(std::env::current_exe()?)
            .env(DIRECTORY, studio.directory.path())
            .output()?)
    }

    fn layout() -> Result<Layout> {
        let directory = PathBuf::from(std::env::var(DIRECTORY)?);
        Ok(Layout::new(&directory, &directory))
    }

    #[test]
    #[ignore = "only run by the tests below"]
    fn saves_more_than_fits() -> Result<()> {
        let store = SqliteStore::open(&layout()?)?;
        let huge = message(50, &"x".repeat(4 << 20));
        let error = store.commit(&[Change::Message(huge)]).unwrap_err();
        assert!(error.to_string().contains("disk is not full"));
        assert_eq!(store.load()?, board());
        Ok(())
    }

    #[test]
    #[ignore = "only run by the tests below"]
    fn opens_with_no_room() -> Result<()> {
        let error = SqliteStore::open(&layout()?).unwrap_err();
        assert!(error.to_string().contains("could not open"), "{error:#}");
        Ok(())
    }

    #[test]
    #[ignore = "only run by the tests below"]
    fn saves_and_dies() -> Result<()> {
        let store = SqliteStore::open(&layout()?)?;
        store.commit(&board_changes())?;
        std::process::abort();
    }

    fn assert_child_passes(test: &str, studio: &Studio, file_size_limit: &str) -> Result<()> {
        let output = run(test, studio, file_size_limit)?;
        let printed = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && printed.contains("1 passed"),
            "{printed}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[test]
    fn refuses_to_save_when_the_disk_is_full() -> Result<()> {
        let studio = Studio::new()?;
        studio.open()?.commit(&board_changes())?;
        // Blocks of 512 or 1024 bytes, depending on the shell: room to open, none for 4 MiB.
        assert_child_passes("other_process::saves_more_than_fits", &studio, "2048")?;
        assert_eq!(studio.open()?.load()?, board());
        Ok(())
    }

    #[test]
    fn refuses_to_open_when_the_disk_is_full() -> Result<()> {
        let studio = Studio::new()?;
        assert_child_passes("other_process::opens_with_no_room", &studio, "0")?;

        studio.open()?.commit(&board_changes())?;
        let before = fs::read(studio.layout.database())?;
        assert_child_passes("other_process::opens_with_no_room", &studio, "0")?;
        assert_eq!(fs::read(studio.layout.database())?, before);
        assert_eq!(studio.open()?.load()?, board());
        Ok(())
    }

    #[test]
    fn sbr_16_a_commit_survives_a_process_that_dies() -> Result<()> {
        let studio = Studio::new()?;
        let output = run("other_process::saves_and_dies", &studio, "unlimited")?;
        assert!(!output.status.success());
        assert_eq!(studio.open()?.load()?, board());
        Ok(())
    }
}
