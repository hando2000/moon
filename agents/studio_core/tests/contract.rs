use std::path::{Path, PathBuf};

use serde_json::json;
use sqlez::connection::Connection;
use studio_core::{model::*, outcome::*, policy::*, recording::*, store::*, tools::*};

#[test]
fn schema_runs_on_sqlite_and_allows_one_open_card() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("studio.sqlite");
    let database = Connection::open_file(&path.to_string_lossy()).unwrap();
    let execute = |sql: &str| database.exec(sql).and_then(|mut run| run());
    execute(CONNECTION_PRAGMAS).unwrap();
    database
        .migrate("studio", &[SCHEMA], &mut |_, _, _| false)
        .unwrap();
    execute("
        INSERT INTO projects(id, root, setup_json) VALUES (1, '/r', '{}');
        INSERT INTO threads(id, project_id, number, name, state_json, route_json, route_reason, created_at, updated_at)
            VALUES (2, 1, 1, 'x', '{}', '[]', '', 0, 0);
        INSERT INTO cards(id, project_id, thread_id, state, body_json, opened_at) VALUES (3, 1, 2, 'open', '{}', 0);
        INSERT INTO cards(id, project_id, thread_id, state, body_json, opened_at) VALUES (4, 1, 2, 'answered', '{}', 0);
        INSERT INTO cards(id, project_id, thread_id, state, body_json, opened_at) VALUES (5, 1, NULL, 'open', '{}', 0);
        INSERT INTO cards(id, project_id, thread_id, state, body_json, opened_at) VALUES (6, 1, NULL, 'open', '{}', 0);").unwrap();
    let cards = || {
        database
            .select_row::<i64>("SELECT count(*) FROM cards")
            .unwrap()()
        .unwrap()
    };
    assert_eq!(cards(), Some(4));
    let second = execute(
        "INSERT INTO cards(id, project_id, thread_id, state, body_json, opened_at) VALUES (7, 1, 2, 'open', '{}', 0)",
    );
    assert!(second.is_err());
    assert_eq!(cards(), Some(4));
    assert_eq!(
        serde_json::to_value(CardState::Open).unwrap(),
        json!("open")
    );
}

#[test]
fn finish_arguments_parse() {
    let done: FinishArguments = serde_json::from_value(json!({ "summary": "Fixed the January total.", "result": "done", "files": ["src/totals.ts"] })).unwrap();
    assert_eq!(done.result, FinishKind::Done);
    let sent_back: FinishArguments = serde_json::from_value(json!({ "summary": "January is still wrong.", "result": "not_passed",
        "problems": [{ "place": "src/totals.ts:41", "sentence": "The last day is left out." }],
        "checks": [{ "requirement": 0, "result": "failed", "sentence": "Total shows 30 hours.", "evidence": ["january.jpg"] }] })).unwrap();
    assert_eq!(sent_back.problems.len(), 1);
    for bad in [
        json!({ "summary": "x" }),
        json!({ "summary": "x", "result": "merged" }),
        json!({ "summary": "x", "result": "done", "extra": 1 }),
    ] {
        assert!(serde_json::from_value::<FinishArguments>(bad).is_err());
    }
    assert!(
        !serde_json::to_string(&finish_tool())
            .unwrap()
            .contains("oneOf")
    );
    assert!(
        !serde_json::to_string(&main_agent_tools())
            .unwrap()
            .contains("oneOf")
    );
}

#[test]
fn tool_calls_parse_and_no_tool_merges() {
    let call: MainAgentCall = serde_json::from_value(json!({ "tool": "create_thread", "arguments": {
        "name": "Wrong January total", "words": "The total is wrong in January", "route": ["build", "test", "release"], "reason": "It is a fix." } })).unwrap();
    let MainAgentCall::CreateThread { route, .. } = call else {
        panic!()
    };
    assert!(route.windows(2).all(|pair| pair[0] < pair[1]));
    serde_json::from_value::<WorkerCall>(
        json!({ "tool": "run_in_app", "arguments": { "script": "check.mjs" } }),
    )
    .unwrap();
    let names: Vec<_> = main_agent_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    assert_eq!(
        names,
        [
            "create_thread",
            "start_session",
            "message_session",
            "ask_user",
            "set_thread"
        ]
    );
    serde_json::from_value::<MainAgentCall>(
        json!({ "tool": "set_thread", "arguments": { "to": "pause" } }),
    )
    .unwrap();
}

#[test]
fn policy_lines() {
    let territory = Territory {
        worktree: "/w".into(),
        scratch: "/s".into(),
        commands_are_confined: true,
        may_write: true,
        may_search_web: false,
    };
    let write = |path: &str| decide(&Action::Write { path: path.into() }, &territory);
    assert_eq!(
        decide(
            &Action::Read {
                path: "/w/a".into(),
                secret: false
            },
            &territory
        ),
        Verdict::Allow(PolicyLine::Pp01)
    );
    assert_eq!(
        decide(
            &Action::Read {
                path: "/etc/hosts".into(),
                secret: false
            },
            &territory
        ),
        Verdict::Ask(PolicyLine::Pp02)
    );
    assert!(matches!(
        decide(
            &Action::Read {
                path: "/h/.ssh/id".into(),
                secret: true
            },
            &territory
        ),
        Verdict::Deny(PolicyLine::Pp02, _)
    ));
    assert_eq!(write("/w/src/a.rs"), Verdict::Allow(PolicyLine::Pp03));
    assert!(matches!(
        write("/w/.git/hooks/pre-commit"),
        Verdict::Deny(PolicyLine::Pp10, _)
    ));
    assert!(matches!(
        write("/w/.GIT"),
        Verdict::Deny(PolicyLine::Pp10, _)
    ));
    assert!(matches!(
        write("/elsewhere"),
        Verdict::Deny(PolicyLine::Pp10, _)
    ));
    assert_eq!(write("/s/check.mjs"), Verdict::Allow(PolicyLine::Pp11));
    let command = |forbidden, wants_out| {
        decide(
            &Action::Command {
                command: "x".into(),
                forbidden,
                wants_out,
            },
            &territory,
        )
    };
    assert_eq!(command(false, false), Verdict::Allow(PolicyLine::Pp07));
    assert_eq!(command(false, true), Verdict::Ask(PolicyLine::Pp08));
    assert!(matches!(
        command(true, false),
        Verdict::Deny(PolicyLine::Pp10, _)
    ));
    assert_eq!(
        decide(&Action::WebSearch, &territory),
        Verdict::Ask(PolicyLine::Pp08)
    );
    let changed = [
        ChangedFile {
            path: "package-lock.json".into(),
            kind: ChangedFileKind::Dependencies,
        },
        ChangedFile {
            path: ".github/workflows/ci.yml".into(),
            kind: ChangedFileKind::RunsSomewhere,
        },
    ];
    assert_eq!(audit(&changed, &[]).len(), 1);
    assert!(audit(&changed, &[PathBuf::from(".github/workflows/ci.yml")]).is_empty());
}

#[test]
fn unknown_test_result_blocks_the_merge() {
    let facts = |tests| GateFacts {
        branch_contains_base: true,
        tests,
        requirements_open: vec![],
        person_left_test_out: false,
        agents_running: 0,
        repository_busy: false,
    };
    assert_eq!(
        merge_gate(&facts(TestsOnCommit::NotRun)),
        [GateBlock::TestsNotRun]
    );
    assert_eq!(
        merge_gate(&facts(TestsOnCommit::Failed)),
        [GateBlock::TestsFailed]
    );
    assert!(merge_gate(&facts(TestsOnCommit::Passed)).is_empty());
    assert!(merge_gate(&facts(TestsOnCommit::NoCommand)).is_empty());
}

#[test]
fn rows_round_trip() {
    let state = ThreadState::Deleted {
        at: 9,
        before: Box::new(ThreadState::Paused {
            reason: PauseReason::Limit {
                provider: "codex".into(),
                until: None,
            },
        }),
    };
    let text = serde_json::to_string(&state).unwrap();
    assert_eq!(serde_json::from_str::<ThreadState>(&text).unwrap(), state);
    let card = CardBody::Stopped {
        error: ErrorCode::E15,
        sentence: "The app does not start.".into(),
        log_tail: String::new(),
    };
    let value = serde_json::to_value(&card).unwrap();
    assert_eq!(value["error"], "E15");
    assert_eq!(serde_json::from_value::<CardBody>(value).unwrap(), card);
}

#[test]
fn run_log_survives_a_line_cut_in_half() {
    use studio_core::run_log::{LogLine, read};
    let line = LogLine::Did {
        at_ms: 1,
        text: "Edited src/total.ts".into(),
    };
    let whole = serde_json::to_string(&line).unwrap();
    assert_eq!(read(&format!("{whole}\n{}", &whole[..20])), vec![line]);
}

#[test]
fn data_directories_with_the_same_last_name_do_not_share_scratch() {
    let scratch =
        |data_dir: &str| Layout::new(Path::new(data_dir), Path::new("/tmp")).scratch(AgentRunId(1));
    assert_ne!(scratch("/one/data"), scratch("/two/data"));
    // Written out, because the name has to stay the same from one build to the next.
    assert_eq!(
        scratch("/one/data"),
        Path::new("/tmp/moon-studio-67fc5f565365b563/1")
    );
}

#[test]
fn a_runner_result_parses_with_and_without_what_went_wrong() {
    let mut result = json!({ "app_started": true, "parts": [{
        "name": { "kind": "requirement", "number": 14 }, "sentence": "The total is right",
        "start_ms": 0, "ok": true, "error": null }],
        "screenshots": ["R14.png"], "page_errors": [], "app_log_tail": "", "recording": null });
    let short: RunnerResult = serde_json::from_value(result.clone()).unwrap();
    assert_eq!(short.parts[0].name, PartName::Requirement { number: 14 });
    assert_eq!(short.script_error, None);
    assert_eq!(short.recording_dropped, None);
    assert_eq!(short.port_taken, None);

    result["recording_dropped"] = json!("a part failed");
    result["script_error"] = json!("the script exports no parts");
    result["port_taken"] = json!(3000);
    let full: RunnerResult = serde_json::from_value(result.clone()).unwrap();
    assert_eq!(full.port_taken, Some(3000));
    assert_eq!(serde_json::to_value(full).unwrap(), result);
}
