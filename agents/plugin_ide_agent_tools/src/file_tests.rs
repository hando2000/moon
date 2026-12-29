use std::{collections::VecDeque, path::PathBuf, sync::Mutex};

use agent_spi::{
    AgentEvent, AgentLoop as _, AgentProfileId, DoneStatus, FakePermissionGate, Model,
    ModelCompletionRequest, ModelFinishReason, ModelMessage, ModelProvider, ModelStreamChunk,
    ModelToolCall, PermissionDecision, PermissionMode, PieceOutcome, RunControls, RunRequest,
    SessionEnvironment, TurnOutcome,
};
use futures::stream::{self, BoxStream};
use gpui::{TestAppContext, UpdateGlobal as _};
use plugin_agent_native_dsh::NativeReactLoop;
use project::{FakeFs, Fs as _, RealFs};

use super::*;

async fn run_tool(
    session: &IdeToolSession,
    name: &str,
    input: Value,
    root: &str,
) -> Result<String> {
    session
        .tools()
        .iter()
        .find(|tool| tool.definition().name == name)
        .with_context(|| format!("missing tool {name}"))?
        .execute(
            input,
            &ToolExecutionContext {
                working_directory: root.into(),
                cancellation: CancellationToken::new(),
                sandbox_selection: None,
            },
        )
        .await
}

async fn fake_project(
    files: Value,
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<Project>, IdeToolSession) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
    });
    let filesystem = FakeFs::new(cx.executor());
    filesystem.insert_tree("/project", files).await;
    let project = Project::test(filesystem.clone(), [Path::new("/project")], cx).await;
    cx.executor().run_until_parked();
    let session = cx.update(|cx| IdeToolSession::new(&project, cx));
    (filesystem, project, session)
}

fn rows(output: &str) -> Vec<&str> {
    let mut rows = output.lines().collect::<Vec<_>>();
    rows.sort_unstable();
    rows
}

#[gpui::test]
async fn search_covers_unsaved_text_and_leaves_out_ignored_files(cx: &mut TestAppContext) {
    let (_, project, session) = fake_project(
        json!({
            ".git": {"config": "needle\n"},
            ".gitignore": "ignored\n",
            "ignored": {"a.rs": "needle\n"},
            "src": {"a.rs": "fn one() {}\n    let needle = 1;\n", "b.txt": "needle\n"},
            "open.rs": "saved\n",
            "many.txt": "row\n".repeat(150),
            "long.txt": format!("long {}\n", "x".repeat(10_000)),
        }),
        cx,
    )
    .await;
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/project/open.rs", cx)
        })
        .await
        .expect("buffer");
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "// needle here\n")], None, cx)
    });

    let all = run_tool(
        &session,
        "search",
        json!({"pattern": "need[l]e"}),
        "/project",
    )
    .await
    .expect("search");
    assert_eq!(
        rows(&all),
        [
            "open.rs:1: // needle here",
            "src/a.rs:2:     let needle = 1;",
            "src/b.txt:1: needle",
        ]
    );
    for (path, expected) in [
        ("src/**/*.rs", vec!["src/a.rs:2:     let needle = 1;"]),
        (
            "src",
            vec!["src/a.rs:2:     let needle = 1;", "src/b.txt:1: needle"],
        ),
        ("open.rs", vec!["open.rs:1: // needle here"]),
        ("nothing/*.rs", vec!["No matches"]),
    ] {
        let found = run_tool(
            &session,
            "search",
            json!({"pattern": "needle", "path": path}),
            "/project",
        )
        .await
        .expect("search");
        assert_eq!(rows(&found), expected, "{path}");
    }
    // A chat that works in a subfolder sees that folder only, with paths relative to it.
    let nested = run_tool(
        &session,
        "search",
        json!({"pattern": "needle", "path": "*.rs"}),
        "/project/src",
    )
    .await
    .expect("search");
    assert_eq!(nested, "a.rs:2:     let needle = 1;");

    let many = run_tool(&session, "search", json!({"pattern": "^row"}), "/project")
        .await
        .expect("search");
    assert_eq!(many.lines().count(), 101);
    assert!(many.lines().last().expect("note").starts_with("[truncated"));
    let long = run_tool(&session, "search", json!({"pattern": "^long"}), "/project")
        .await
        .expect("search");
    assert!(long.len() < 1000, "{}", long.len());
    assert!(
        run_tool(&session, "search", json!({"pattern": "("}), "/project")
            .await
            .is_err()
    );
}

#[gpui::test]
async fn read_range_numbers_lines_and_prefers_unsaved_text(cx: &mut TestAppContext) {
    let (_, project, session) = fake_project(
        json!({"a.txt": "one\ntwo\nthree\n", "big.txt": "x\n".repeat(3000)}),
        cx,
    )
    .await;
    let read = async |path: &str, start: u32, end: u32| {
        run_tool(
            &session,
            "read_range",
            json!({"path": path, "start_line": start, "end_line": end}),
            "/project",
        )
        .await
    };
    assert_eq!(
        read("a.txt", 2, 3).await.expect("lines"),
        "2: two\n3: three\n"
    );
    assert_eq!(
        read("a.txt", 1, 2).await.expect("lines"),
        "1: one\n2: two\n[showing lines 1-2 of 3]"
    );
    assert!(read("a.txt", 4, 5).await.is_err());
    assert!(read("a.txt", 0, 1).await.is_err());
    assert!(read("a.txt", 3, 2).await.is_err());
    let big = read("big.txt", 1, 3000).await.expect("lines");
    assert!(big.ends_with("[showing lines 1-1000 of 3000]"));

    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/project/a.txt", cx)
        })
        .await
        .expect("buffer");
    buffer.update(cx, |buffer, cx| buffer.edit([(0..3, "ONE")], None, cx));
    assert!(
        read("a.txt", 1, 1)
            .await
            .expect("lines")
            .starts_with("1: ONE\n")
    );
}

#[gpui::test]
async fn files_are_created_and_edited_on_disk_without_an_editor(cx: &mut TestAppContext) {
    let (filesystem, project, session) = fake_project(json!({"src": {"a.rs": "old\n"}}), cx).await;
    run_tool(
        &session,
        "edit_editor_buffer",
        json!({"path": "src/a.rs", "old_text": "old", "new_text": "new"}),
        "/project",
    )
    .await
    .expect("edit");
    assert_eq!(
        filesystem
            .load(Path::new("/project/src/a.rs"))
            .await
            .expect("file"),
        "new\n"
    );
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/project/src/a.rs", cx)
        })
        .await
        .expect("buffer");
    buffer.update(cx, |buffer, cx| buffer.undo(cx));
    assert_eq!(buffer.read_with(cx, |buffer, _| buffer.text()), "old\n");

    let create = json!({"path": "src/b.rs", "content": "created\n"});
    run_tool(&session, "create_file", create.clone(), "/project")
        .await
        .expect("create");
    assert_eq!(
        filesystem
            .load(Path::new("/project/src/b.rs"))
            .await
            .expect("file"),
        "created\n"
    );
    assert!(
        run_tool(&session, "create_file", create, "/project")
            .await
            .is_err(),
        "an existing file is not replaced"
    );
}

#[gpui::test]
async fn text_typed_while_the_file_is_saved_stays_apart_from_the_agent_s_edit(
    cx: &mut TestAppContext,
) {
    let (_, project, session) = fake_project(json!({"a.rs": "old\n"}), cx).await;
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/project/a.rs", cx)
        })
        .await
        .expect("buffer");
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "// one\n")], None, cx));
    let saved = Arc::new(Mutex::new(Vec::new()));
    cx.update(|cx| {
        let saved = saved.clone();
        cx.subscribe(&buffer, move |buffer, event: &language::BufferEvent, cx| {
            if !matches!(event, language::BufferEvent::Saved) {
                return;
            }
            let first = {
                let buffer = buffer.read(cx);
                let mut saved = saved.lock().expect("saved");
                saved.push(buffer.rope_for_version(buffer.saved_version()).to_string());
                saved.len() == 1
            };
            if first {
                buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "// two\n")], None, cx));
            }
        })
        .detach();
    });
    run_tool(
        &session,
        "edit_editor_buffer",
        json!({"path": "a.rs", "old_text": "old", "new_text": "new"}),
        "/project",
    )
    .await
    .expect("edit");
    assert_eq!(
        *saved.lock().expect("saved"),
        [
            "// one\nold\n",
            "// two\n// one\nold\n",
            "// two\n// one\nnew\n"
        ]
    );
}

#[gpui::test]
async fn tools_refuse_files_outside_the_project_and_git_metadata(cx: &mut TestAppContext) {
    let (filesystem, _project, session) = fake_project(
        json!({".git": {"config": "secret\n"}, "a.txt": "secret\n"}),
        cx,
    )
    .await;
    filesystem
        .insert_tree("/outside", json!({"secret.txt": "secret\n"}))
        .await;
    filesystem
        .create_symlink(Path::new("/project/link"), PathBuf::from("/outside"))
        .await
        .expect("symlink");
    cx.executor().run_until_parked();
    for path in [
        "../outside/secret.txt",
        "/outside/secret.txt",
        "link/secret.txt",
        ".git/config",
        ".GIT/config",
        "",
    ] {
        for (tool, input) in [
            (
                "read_range",
                json!({"path": path, "start_line": 1, "end_line": 1}),
            ),
            (
                "edit_editor_buffer",
                json!({"path": path, "old_text": "secret", "new_text": "changed"}),
            ),
            ("read_editor_buffer", json!({"path": path})),
        ] {
            let result = run_tool(&session, tool, input, "/project").await;
            assert!(result.is_err(), "{tool} {path}: {result:?}");
        }
    }
    for path in [
        "../outside/new.txt",
        "link/new.txt",
        ".git/hooks/post-commit",
    ] {
        let result = run_tool(
            &session,
            "create_file",
            json!({"path": path, "content": "x"}),
            "/project",
        )
        .await;
        assert!(result.is_err(), "{path}: {result:?}");
    }
    let found = run_tool(&session, "search", json!({"pattern": "secret"}), "/project")
        .await
        .expect("search");
    assert_eq!(found, "a.txt:1: secret");
    assert_eq!(
        filesystem
            .load(Path::new("/outside/secret.txt"))
            .await
            .expect("file"),
        "secret\n"
    );
}

/// Git runs programs that a repository's configuration names, and a sandboxed command can write
/// one next to what it builds.
#[gpui::test]
async fn files_the_sandbox_built_do_not_register_a_repository(cx: &mut TestAppContext) {
    let (filesystem, project, session) =
        fake_project(json!({".git": {}, "a.txt": "a\n"}), cx).await;
    let target = agent_sandbox::AgentTargets::directory().join("0/target");
    filesystem
        .insert_tree(
            &target,
            json!({"planted": {".git": {}, "a.rs": "secret\n"}}),
        )
        .await;
    filesystem
        .create_symlink(Path::new("/project/link"), target.clone())
        .await
        .expect("symlink");
    cx.executor().run_until_parked();
    let absolute = target.join("planted/a.rs");
    let up = format!("..{}", absolute.display());
    for path in [&*absolute.to_string_lossy(), &up, "link/planted/a.rs"] {
        for (tool, input) in [
            (
                "read_range",
                json!({"path": path, "start_line": 1, "end_line": 1}),
            ),
            (
                "edit_editor_buffer",
                json!({"path": path, "old_text": "secret", "new_text": "changed"}),
            ),
            (
                "create_file",
                json!({"path": format!("{path}.new"), "content": "x"}),
            ),
        ] {
            let result = run_tool(&session, tool, input, "/project").await;
            assert!(result.is_err(), "{tool} {path}: {result:?}");
        }
    }
    cx.executor().run_until_parked();
    let repositories = project.read_with(cx, |project, cx| {
        project
            .git_store()
            .read(cx)
            .repositories()
            .values()
            .map(|repository| repository.read(cx).work_directory_abs_path.to_path_buf())
            .collect::<Vec<_>>()
    });
    assert_eq!(repositories, [PathBuf::from("/project")]);
}

struct Script {
    calls: Mutex<VecDeque<(&'static str, Value)>>,
    requests: Mutex<Vec<ModelCompletionRequest>>,
}

#[async_trait]
impl ModelProvider for Script {
    fn provider_id(&self) -> &str {
        "script"
    }

    async fn list_models(&self, _: bool) -> Result<Vec<Model>> {
        Ok(Vec::new())
    }

    async fn stream_completion(
        &self,
        request: ModelCompletionRequest,
        _: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelStreamChunk>>> {
        let mut requests = self.requests.lock().expect("requests");
        let chunks = match self.calls.lock().expect("calls").pop_front() {
            Some((name, input)) => vec![
                ModelStreamChunk::ToolCall(ModelToolCall {
                    id: format!("call-{}", requests.len()),
                    name: name.into(),
                    input,
                }),
                ModelStreamChunk::Finished(ModelFinishReason::ToolCalls),
            ],
            None => vec![ModelStreamChunk::Finished(ModelFinishReason::Stop)],
        };
        requests.push(request);
        Ok(stream::iter(chunks.into_iter().map(Ok)).boxed())
    }
}

/// The whole path on real files: the loop, the tools, the operating system's sandbox and Cargo.
#[gpui::test]
async fn an_agent_fixes_a_compile_error(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        workspace::AppState::test(cx);
        agent_pieces::init(cx).expect("pieces");
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                let content = serde_json::from_value(json!({"harness": {"pieces": {"*": {
                    "enclosing_symbols": true, "failure_packet": true, "read_symbol": true,
                }}}}))
                .expect("settings");
                *settings.namespace_mut::<agent_pieces::NativeAgentSettingsContent>() = content;
            })
        });
    });
    let folder = tempfile::tempdir().expect("folder");
    let root = folder.path().canonicalize().expect("canonical folder");
    std::fs::create_dir(root.join("src")).expect("src");
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("manifest");
    std::fs::write(
        root.join("Cargo.lock"),
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    )
    .expect("lock file");
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn double(value: u32) -> u32 {\n    value + value\n}\n",
    )
    .expect("source");

    let filesystem = Arc::new(RealFs::new(None, cx.executor()));
    let project = Project::test(filesystem, [root.as_path()], cx).await;
    project.read_with(cx, |project, _| {
        project.languages().add(language::rust_lang())
    });
    let ide = cx.update(|cx| IdeToolSession::new(&project, cx));
    let turn = cx
        .update(|cx| agent_pieces::TurnPieces::for_turn(&project, &root, None, cx))
        .await;
    assert_eq!(turn.pieces.len(), 3);
    let mut environment = SessionEnvironment::default();
    environment.tools = ide.tools().iter().chain(&turn.tools).cloned().collect();
    environment.pieces = turn.pieces.clone();

    let script = Arc::new(Script {
        calls: Mutex::new(VecDeque::from([
            ("search", json!({"pattern": "fn double"})),
            (
                "read_range",
                json!({"path": "src/lib.rs", "start_line": 1, "end_line": 3}),
            ),
            (
                "edit_editor_buffer",
                json!({"path": "src/lib.rs", "old_text": "value + value", "new_text": "\"two\""}),
            ),
            ("run_command", json!({"command": "cargo check"})),
            (
                "read_symbol",
                json!({"path": "src/lib.rs", "symbol": "double"}),
            ),
            (
                "edit_editor_buffer",
                json!({"path": "src/lib.rs", "old_text": "\"two\"", "new_text": "value * 2"}),
            ),
            ("run_command", json!({"command": "cargo check"})),
        ])),
        requests: Mutex::new(Vec::new()),
    });
    let agent = NativeReactLoop::new(script.clone(), []).expect("native loop");
    let sandbox = agent.default_sandbox(&root).expect("a default sandbox");
    environment.sandbox_selection = Some(Arc::new(agent_spi::SandboxSelection::new(sandbox)));
    let gate = Arc::new(FakePermissionGate::new(vec![
        PermissionDecision::AllowOnce;
        4
    ]));
    let (_steering, steering) = tokio::sync::mpsc::channel(1);
    let (_permissions, permission) = tokio::sync::watch::channel(PermissionMode::AcceptEdits);
    let events = agent
        .execute_run(
            AgentProfileId::new_static("native-fix-test"),
            RunRequest {
                prompt: "Make double use multiplication".into(),
                model: None,
                reasoning: None,
                model_options: Default::default(),
                cwd: root.to_string_lossy().into_owned(),
                permission: PermissionMode::AcceptEdits,
                resume: None,
                fork: None,
                attachments: Vec::new(),
                skills: Vec::new(),
                auto_compact_tokens: None,
                agent_options: Default::default(),
                drop_prompt: None,
                ephemeral: false,
                profile: None,
            },
            Arc::new(environment),
            RunControls {
                request_input: Box::new(|_| panic!("permissions must use PermissionGate")),
                steering,
                interrupt: CancellationToken::new(),
                permission,
                mode: agent_spi::fixed_agent_mode(agent_spi::AgentMode::Edit),
                permission_gate: Some(gate.clone()),
                session_id: "fix-test".into(),
                trusted: true,
            },
        )
        .await
        .expect("run")
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .map(|event| event.expect("event"))
        .collect::<Vec<_>>();

    let requests = script.requests.lock().expect("requests");
    let results = requests
        .last()
        .expect("last request")
        .messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::ToolResult {
                content, is_error, ..
            } => Some((content.as_str(), *is_error)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        results
            .iter()
            .map(|(_, is_error)| *is_error)
            .collect::<Vec<_>>(),
        [false, false, false, true, false, false, false],
        "{results:#?}"
    );
    assert!(results[0].0.starts_with("src/lib.rs:1: pub fn double"));
    assert!(
        results[3].0.contains("mismatched types"),
        "{}",
        results[3].0
    );
    assert!(results[4].0.contains("\"two\""), "{}", results[4].0);
    assert!(results[6].0.contains("Finished"), "{}", results[6].0);
    assert_eq!(
        std::fs::read_to_string(root.join("src/lib.rs")).expect("source"),
        "pub fn double(value: u32) -> u32 {\n    value * 2\n}\n"
    );

    let contained = agent_sandbox::capabilities().contains_commands();
    println!("the operating system confined the commands: {contained}");
    let [
        ..,
        AgentEvent::TurnRecorded { record },
        AgentEvent::Done { status, .. },
    ] = events.as_slice()
    else {
        panic!("{events:?}");
    };
    assert_eq!(*status, DoneStatus::Completed);
    assert_eq!(record.outcome, TurnOutcome::Completed);
    assert_eq!(record.check_passed, Some(true));
    assert_eq!(record.tools[3].sandboxed, Some(contained));
    let packet = &record.tools[3].pieces[0];
    assert_eq!(packet.piece, agent_pieces::FAILURE_PACKET.into());
    // A busy machine may miss the deadline; a piece must never fail.
    assert!(
        matches!(
            packet.outcome,
            PieceOutcome::Applied | PieceOutcome::TimedOut
        ),
        "{packet:?}"
    );
    println!("failure packet: {packet:?}\n{}", results[3].0);
    let asked = gate
        .requests()
        .iter()
        .map(|(request, _)| request.contained)
        .collect::<Vec<_>>();
    assert_eq!(asked, [false, contained, false, contained]);
}
