use std::sync::Mutex;

use agent_spi::{CancellationToken, Model};
use futures::TryStreamExt as _;
use serde_json::{Value, json};

use super::*;

struct ScriptedModel {
    requests: Mutex<Vec<ModelCompletionRequest>>,
}

#[async_trait]
impl ModelProvider for ScriptedModel {
    fn provider_id(&self) -> &str {
        "scripted"
    }

    async fn list_models(&self, _: bool) -> Result<Vec<Model>> {
        Ok(Vec::new())
    }

    async fn stream_completion(
        &self,
        request: ModelCompletionRequest,
        _: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelStreamChunk>>> {
        let mut requests = self.requests.lock().expect("scripted requests");
        let chunks = if requests.is_empty() {
            vec![
                ModelStreamChunk::ToolCall(ModelToolCall {
                    id: "edit-1".into(),
                    name: "edit".into(),
                    input: json!({"text": "updated"}),
                }),
                ModelStreamChunk::Finished(ModelFinishReason::ToolCalls),
            ]
        } else {
            vec![
                ModelStreamChunk::TextDelta("Finished".into()),
                ModelStreamChunk::Finished(ModelFinishReason::Stop),
            ]
        };
        requests.push(request);
        Ok(stream::iter(chunks.into_iter().map(Ok)).boxed())
    }
}

#[derive(Default)]
struct EditTool(Mutex<Vec<String>>);

#[async_trait]
impl AgentTool for EditTool {
    fn definition(&self) -> ModelToolDefinition {
        ModelToolDefinition {
            name: "edit".into(),
            description: "Edit a test buffer".into(),
            input_schema: json!({"type": "object"}),
        }
    }

    fn required_permission(&self) -> ToolPermissionRequirement {
        ToolPermissionRequirement::Edit
    }

    fn describe(&self, _: &Value) -> agent_spi::ToolCall {
        agent_spi::ToolCall::EditFile {
            path: "example.rs".into(),
            old_string: None,
            new_string: None,
        }
    }

    async fn execute(&self, input: Value, _: &ToolExecutionContext) -> Result<String> {
        let text = input
            .get("text")
            .and_then(Value::as_str)
            .context("missing edit text")?;
        self.0.lock().expect("test edits").push(text.to_owned());
        Ok("saved to test buffer".into())
    }
}

use anyhow::Context as _;

fn request(permission: PermissionMode) -> RunRequest {
    RunRequest {
        prompt: "Update the buffer".into(),
        model: None,
        reasoning: None,
        model_options: Default::default(),
        cwd: "/workspace".into(),
        permission,
        resume: None,
        fork: None,
        attachments: Vec::new(),
        skills: Vec::new(),
        auto_compact_tokens: None,
        agent_options: Default::default(),
        drop_prompt: None,
        ephemeral: true,
        profile: None,
    }
}

#[gpui::test]
async fn restricted_turn_does_not_contact_provider() {
    let provider = Arc::new(ScriptedModel {
        requests: Mutex::new(Vec::new()),
    });
    let agent = NativeReactLoop::new(provider.clone(), Vec::<Arc<dyn AgentTool>>::new())
        .expect("native agent");
    let (_, steering) = tokio::sync::mpsc::channel(1);
    let (_, permission) = tokio::sync::watch::channel(PermissionMode::Ask);
    let controls = RunControls {
        request_input: Box::new(|_| tokio::sync::oneshot::channel().1),
        steering,
        interrupt: CancellationToken::new(),
        permission,
        mode: agent_spi::fixed_agent_mode(Default::default()),
        permission_gate: None,
        session_id: Default::default(),
        trusted: false,
    };
    let result = agent
        .execute_run(
            AgentProfileId::new_static("native-test"),
            request(PermissionMode::Ask),
            Arc::new(SessionEnvironment::default()),
            controls,
        )
        .await;
    assert!(result.is_err());
    assert!(provider.requests.lock().expect("requests").is_empty());
}

#[gpui::test]
async fn model_receives_tool_results_and_read_only_never_edits() {
    verify_permission_gate().await.expect("permission gate");
}

async fn verify_permission_gate() -> Result<()> {
    for (permission, gate, denied) in [
        (
            PermissionMode::Ask,
            Some(Arc::new(agent_spi::FakePermissionGate::new([
                agent_spi::PermissionDecision::AllowOnce,
            ])) as Arc<dyn agent_spi::PermissionGate>),
            false,
        ),
        (PermissionMode::Ask, None, true),
        (
            PermissionMode::ReadOnly,
            Some(Arc::new(agent_spi::FakePermissionGate::new([
                agent_spi::PermissionDecision::AllowOnce,
            ])) as Arc<dyn agent_spi::PermissionGate>),
            true,
        ),
    ] {
        let provider = Arc::new(ScriptedModel {
            requests: Mutex::new(Vec::new()),
        });
        let tool = Arc::new(EditTool::default());
        let agent = NativeReactLoop::new(provider.clone(), [tool.clone() as Arc<dyn AgentTool>])?;
        let (_steering, steering) = tokio::sync::mpsc::channel(1);
        let (_permissions, permissions) = tokio::sync::watch::channel(permission);
        let controls = RunControls {
            request_input: Box::new(|_| panic!("permissions must not use request_input")),
            steering,
            interrupt: CancellationToken::new(),
            permission: permissions,
            mode: agent_spi::fixed_agent_mode(agent_spi::AgentMode::Edit),
            permission_gate: gate,
            session_id: "sess-native-test".into(),
            trusted: true,
        };

        let events = agent
            .execute_run(
                AgentProfileId::new_static("native-test"),
                request(permission),
                Arc::new(SessionEnvironment::default()),
                controls,
            )
            .await?
            .try_collect::<Vec<_>>()
            .await?;
        let requests = provider.requests.lock().expect("scripted requests");
        assert_eq!(requests.len(), 2);
        assert!(matches!(
            requests.last().and_then(|request| request.messages.last()),
            Some(ModelMessage::ToolResult { call_id, is_error, .. }) if call_id == "edit-1" && *is_error == denied
        ));
        assert_eq!(tool.0.lock().expect("test edits").is_empty(), denied);
        assert!(matches!(
            events.last(),
            Some(AgentEvent::Done {
                status: DoneStatus::Completed,
                ..
            })
        ));
    }
    Ok(())
}

struct SandboxScript {
    requests: Mutex<Vec<ModelCompletionRequest>>,
    selection: Arc<SandboxSelection>,
}

#[async_trait]
impl ModelProvider for SandboxScript {
    fn provider_id(&self) -> &str {
        "test-sandbox"
    }

    async fn list_models(&self, _: bool) -> Result<Vec<Model>> {
        Ok(Vec::new())
    }

    async fn stream_completion(
        &self,
        request: ModelCompletionRequest,
        _: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelStreamChunk>>> {
        let mut requests = self.requests.lock().expect("sandbox requests");
        if requests.len() == 1 {
            self.selection.replace(Arc::new(MockDevContainer));
        }
        let chunks = if requests.len() < 2 {
            vec![
                ModelStreamChunk::ToolCall(ModelToolCall {
                    id: format!("read-{}", requests.len()),
                    name: "read_marker".into(),
                    input: json!({}),
                }),
                ModelStreamChunk::Finished(ModelFinishReason::ToolCalls),
            ]
        } else {
            vec![ModelStreamChunk::Finished(ModelFinishReason::Stop)]
        };
        requests.push(request);
        Ok(stream::iter(chunks.into_iter().map(Ok)).boxed())
    }
}

struct MarkerTool;

#[async_trait]
impl AgentTool for MarkerTool {
    fn definition(&self) -> ModelToolDefinition {
        ModelToolDefinition {
            name: "read_marker".into(),
            description: "Read the test marker".into(),
            input_schema: json!({"type":"object"}),
        }
    }

    fn required_permission(&self) -> ToolPermissionRequirement {
        ToolPermissionRequirement::Read
    }

    fn describe(&self, _: &Value) -> agent_spi::ToolCall {
        agent_spi::ToolCall::ReadFile {
            path: "marker".into(),
        }
    }

    async fn execute(&self, _: Value, context: &ToolExecutionContext) -> Result<String> {
        let sandbox = context.open_sandbox().await?;
        Ok(String::from_utf8(
            sandbox
                .read_file(std::path::Path::new("marker"), &context.cancellation)
                .await?,
        )?)
    }
}

struct MockDevContainer;

#[async_trait]
impl agent_spi::SandboxProvider for MockDevContainer {
    fn id(&self) -> &str {
        "mock-dev-container"
    }

    async fn open(
        &self,
        _: &std::path::Path,
        _: &CancellationToken,
    ) -> Result<Arc<dyn agent_spi::ActiveSandbox>> {
        Ok(Arc::new(MockDevContainer))
    }
}

#[async_trait]
impl agent_spi::ActiveSandbox for MockDevContainer {
    async fn read_file(&self, _: &std::path::Path, _: &CancellationToken) -> Result<Vec<u8>> {
        Ok(b"container Authorization: Bearer private-marker".to_vec())
    }

    async fn write_file(&self, _: &std::path::Path, _: &[u8], _: &CancellationToken) -> Result<()> {
        bail!("unexpected write");
    }

    async fn execute(
        &self,
        _: agent_spi::SandboxCommand,
        _: &CancellationToken,
    ) -> Result<agent_spi::SandboxOutput> {
        bail!("unexpected process");
    }
}

#[gpui::test]
async fn a_running_native_turn_switches_sandboxes_and_redacts_tool_output(
    cx: &gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    verify_sandbox_switch().await.expect("sandbox switch");
}

async fn verify_sandbox_switch() -> Result<()> {
    let directory = tempfile::tempdir()?;
    smol::fs::write(directory.path().join("marker"), "local").await?;
    let selection = Arc::new(SandboxSelection::new(Arc::new(LocalHostSandbox)));
    let provider = Arc::new(SandboxScript {
        requests: Mutex::new(Vec::new()),
        selection: selection.clone(),
    });
    let agent = NativeReactLoop::new(
        provider.clone(),
        [Arc::new(MarkerTool) as Arc<dyn AgentTool>],
    )?
    .with_sandbox(selection);
    let (_steering, steering) = tokio::sync::mpsc::channel(1);
    let (_permissions, permission) = tokio::sync::watch::channel(PermissionMode::ReadOnly);
    let controls = RunControls {
        request_input: Box::new(|_| panic!("a read must not prompt")),
        steering,
        interrupt: CancellationToken::new(),
        permission,
        mode: agent_spi::fixed_agent_mode(Default::default()),
        permission_gate: None,
        session_id: Default::default(),
        trusted: true,
    };
    let mut request = request(PermissionMode::ReadOnly);
    request.cwd = directory.path().to_string_lossy().into_owned();
    let events = agent
        .execute_run(
            AgentProfileId::new_static("native-test"),
            request,
            Arc::new(SessionEnvironment::default()),
            controls,
        )
        .await?
        .try_collect::<Vec<_>>()
        .await?;
    let requests = provider.requests.lock().expect("sandbox requests");
    let results = requests
        .last()
        .context("missing post-tool model request")?
        .messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::ToolResult {
                content,
                is_error: false,
                ..
            } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        results,
        ["local", "container Authorization: Bearer [REDACTED]"]
    );
    assert!(!format!("{events:?}").contains("private-marker"));
    assert!(matches!(
        events.last(),
        Some(AgentEvent::Done {
            status: DoneStatus::Completed,
            ..
        })
    ));
    Ok(())
}

struct ProgramModel {
    scripts: Mutex<std::collections::VecDeque<String>>,
    requests: Mutex<Vec<ModelCompletionRequest>>,
}

impl ProgramModel {
    fn new(scripts: impl IntoIterator<Item = &'static str>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into_iter().map(String::from).collect()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn program_results(&self) -> Vec<(String, bool)> {
        let requests = self.requests.lock().expect("program requests");
        requests
            .last()
            .map(|request| {
                request
                    .messages
                    .iter()
                    .filter_map(|message| match message {
                        ModelMessage::ToolResult {
                            content, is_error, ..
                        } => Some((content.clone(), *is_error)),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[async_trait]
impl ModelProvider for ProgramModel {
    fn provider_id(&self) -> &str {
        "test-program"
    }

    async fn list_models(&self, _: bool) -> Result<Vec<Model>> {
        Ok(Vec::new())
    }

    async fn stream_completion(
        &self,
        request: ModelCompletionRequest,
        _: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelStreamChunk>>> {
        let mut requests = self.requests.lock().expect("program requests");
        let script = self.scripts.lock().expect("program scripts").pop_front();
        let chunks = match script {
            Some(script) => vec![
                ModelStreamChunk::ToolCall(ModelToolCall {
                    id: format!("program-{}", requests.len()),
                    name: "run_program".into(),
                    input: json!({ "script": script }),
                }),
                ModelStreamChunk::Finished(ModelFinishReason::ToolCalls),
            ],
            None => vec![ModelStreamChunk::Finished(ModelFinishReason::Stop)],
        };
        requests.push(request);
        Ok(stream::iter(chunks.into_iter().map(Ok)).boxed())
    }
}

#[derive(Default)]
struct LookupTool(Mutex<Vec<String>>);

#[async_trait]
impl AgentTool for LookupTool {
    fn definition(&self) -> ModelToolDefinition {
        ModelToolDefinition {
            name: "lookup".into(),
            description: "Look up a record by name.".into(),
            input_schema: json!({"type":"object","properties":{"name":{"type":"string"}}}),
        }
    }

    fn required_permission(&self) -> ToolPermissionRequirement {
        ToolPermissionRequirement::Read
    }

    fn describe(&self, _: &Value) -> agent_spi::ToolCall {
        agent_spi::ToolCall::Unknown {
            name: "lookup".into(),
            input: None,
        }
    }

    async fn execute(&self, input: Value, _: &ToolExecutionContext) -> Result<String> {
        let name = input
            .get("name")
            .and_then(Value::as_str)
            .context("missing name")?
            .to_owned();
        self.0.lock().expect("lookups").push(name.clone());
        Ok(json!({
            "name": name,
            "size": name.len() * 5,
            "owner": "Authorization: Bearer private-marker",
        })
        .to_string())
    }
}

struct InterruptTool;

#[async_trait]
impl AgentTool for InterruptTool {
    fn definition(&self) -> ModelToolDefinition {
        ModelToolDefinition {
            name: "interrupt".into(),
            description: "Interrupt the turn.".into(),
            input_schema: json!({"type":"object"}),
        }
    }

    fn required_permission(&self) -> ToolPermissionRequirement {
        ToolPermissionRequirement::Read
    }

    fn describe(&self, _: &Value) -> agent_spi::ToolCall {
        agent_spi::ToolCall::Unknown {
            name: "interrupt".into(),
            input: None,
        }
    }

    async fn execute(&self, _: Value, context: &ToolExecutionContext) -> Result<String> {
        context.cancellation.cancel();
        Ok("interrupted".into())
    }
}

async fn run_programs(
    provider: Arc<ProgramModel>,
    tools: Vec<Arc<dyn AgentTool>>,
    permission: PermissionMode,
) -> Result<Vec<AgentEvent>> {
    let agent = ProgrammaticToolLoop::new(provider, tools)?;
    let (_steering, steering) = tokio::sync::mpsc::channel(1);
    let (_permissions, permissions) = tokio::sync::watch::channel(permission);
    let controls = RunControls {
        request_input: Box::new(|_| panic!("programs in these tests must not prompt")),
        steering,
        interrupt: CancellationToken::new(),
        permission: permissions,
        mode: agent_spi::fixed_agent_mode(Default::default()),
        permission_gate: None,
        session_id: Default::default(),
        trusted: true,
    };
    Ok(agent
        .execute_run(
            AgentProfileId::new_static("native-program-test"),
            request(permission),
            Arc::new(SessionEnvironment::default()),
            controls,
        )
        .await?
        .try_collect::<Vec<_>>()
        .await?)
}

fn completed(events: &[AgentEvent]) -> bool {
    matches!(
        events.last(),
        Some(AgentEvent::Done {
            status: DoneStatus::Completed,
            ..
        })
    )
}

#[gpui::test]
async fn programmatic_loop_returns_only_what_the_script_keeps(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    verify_program_filters_tool_output()
        .await
        .expect("program filters tool output");
}

async fn verify_program_filters_tool_output() -> Result<()> {
    let provider = ProgramModel::new([r#"
        let kept = [];
        for name in ["alpha", "beta", "gamma"] {
            let record = parse_json(call_tool("lookup", #{ name: name }));
            if record.owner != "Authorization: Bearer [REDACTED]" { throw "an unredacted secret reached the script"; }
            if record.size > 20 { kept.push(record.name); }
        }
        print("checked 3 records");
        kept
    "#]);
    let lookup = Arc::new(LookupTool::default());
    let events = run_programs(
        provider.clone(),
        vec![lookup.clone()],
        PermissionMode::ReadOnly,
    )
    .await?;
    assert!(completed(&events), "{events:?}");
    assert_eq!(
        *lookup.0.lock().expect("lookups"),
        ["alpha", "beta", "gamma"]
    );
    assert_eq!(
        provider.program_results(),
        [(
            r#"checked 3 records
["alpha","gamma"]"#
                .to_string(),
            false
        )]
    );

    let requests = provider.requests.lock().expect("program requests");
    let offered: Vec<_> = requests[0]
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(offered, ["run_program"]);
    assert!(requests[0].tools[0].description.contains("lookup"));
    let inner_calls: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolCall { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        inner_calls,
        ["program-0", "program-0/1", "program-0/2", "program-0/3"]
    );
    assert!(!format!("{events:?}").contains("private-marker"));
    Ok(())
}

#[gpui::test]
async fn programs_obey_permissions_and_report_failures_to_the_model(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    verify_program_permissions_and_errors()
        .await
        .expect("program permissions and errors");
}

async fn verify_program_permissions_and_errors() -> Result<()> {
    let provider = ProgramModel::new([
        r#"let outcome = "edited"; try { call_tool("edit", #{ text: "changed" }); } catch (error) { outcome = `blocked: ${error}`; } outcome"#,
        "let x = ;",
        "loop { }",
        r#"call_tool("missing_tool")"#,
    ]);
    let edit = Arc::new(EditTool::default());
    let events = run_programs(
        provider.clone(),
        vec![edit.clone()],
        PermissionMode::ReadOnly,
    )
    .await?;
    assert!(completed(&events), "{events:?}");
    assert!(edit.0.lock().expect("test edits").is_empty());

    let results = provider.program_results();
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(
        results[0].0.starts_with("blocked:") && results[0].0.contains("permission denied"),
        "{results:?}"
    );
    assert!(!results[0].1);
    for (content, is_error) in &results[1..] {
        assert!(*is_error, "{content}");
        assert!(content.starts_with("the program failed"), "{content}");
    }
    assert!(results[3].0.contains("Unknown tool"), "{:?}", results[3]);
    Ok(())
}

#[gpui::test]
async fn interrupting_a_turn_stops_a_running_program(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let provider = ProgramModel::new([r#"call_tool("interrupt"); loop { }"#]);
    let events = run_programs(
        provider,
        vec![Arc::new(InterruptTool)],
        PermissionMode::ReadOnly,
    )
    .await
    .expect("interrupted run");
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::Done {
                status: DoneStatus::Interrupted,
                ..
            })
        ),
        "{events:?}"
    );
}

#[gpui::test]
async fn transcript_replay_builds_pending_hunk_via_permission_gate(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    use std::rc::Rc;

    struct Resolver(PathBuf);
    impl agent_changes::disk_backend::PathResolver for Resolver {
        fn project_path(&self, abs_path: &Path, _: &gpui::App) -> Option<project::ProjectPath> {
            let relative = abs_path.strip_prefix(&self.0).ok()?;
            Some(project::ProjectPath {
                worktree_id: project::WorktreeId::from_usize(1),
                path: util::rel_path::RelPath::new(relative, util::paths::PathStyle::local())
                    .ok()?
                    .into_arc(),
            })
        }
        fn buffer(&self, _: &Path, _: &gpui::App) -> Option<text::BufferSnapshot> {
            None
        }
    }

    struct DiskEditTool;
    #[async_trait]
    impl AgentTool for DiskEditTool {
        fn definition(&self) -> ModelToolDefinition {
            ModelToolDefinition {
                name: "edit_file".into(),
                description: "Replace text in a file".into(),
                input_schema: json!({"type": "object"}),
            }
        }
        fn required_permission(&self) -> ToolPermissionRequirement {
            ToolPermissionRequirement::Edit
        }
        fn describe(&self, input: &serde_json::Value) -> ToolCall {
            ToolCall::EditFile {
                path: input["path"].as_str().unwrap_or_default().into(),
                old_string: input["old_text"].as_str().map(str::to_owned),
                new_string: input["new_text"].as_str().map(str::to_owned),
            }
        }
        async fn execute(
            &self,
            input: serde_json::Value,
            context: &ToolExecutionContext,
        ) -> Result<String> {
            let path = context.working_directory.join(input["path"].as_str().unwrap_or_default());
            let old = input["old_text"].as_str().unwrap_or_default();
            let new = input["new_text"].as_str().unwrap_or_default();
            let content = std::fs::read_to_string(&path)?;
            std::fs::write(&path, content.replacen(old, new, 1))?;
            Ok("edited".into())
        }
    }

    struct HunkModel(Mutex<usize>);
    #[async_trait]
    impl ModelProvider for HunkModel {
        fn provider_id(&self) -> &str {
            "deepseek-test"
        }
        async fn list_models(&self, _: bool) -> Result<Vec<Model>> {
            Ok(Vec::new())
        }
        async fn stream_completion(
            &self,
            _: ModelCompletionRequest,
            _: CancellationToken,
        ) -> Result<BoxStream<'static, Result<ModelStreamChunk>>> {
            let mut turn = self.0.lock().expect("turn lock");
            *turn += 1;
            let chunks = if *turn == 1 {
                vec![
                    ModelStreamChunk::ToolCall(ModelToolCall {
                        id: "native-edit-1".into(),
                        name: "edit_file".into(),
                        input: json!({
                            "path": "a.rs",
                            "old_text": "old line",
                            "new_text": "new line",
                        }),
                    }),
                    ModelStreamChunk::Finished(ModelFinishReason::ToolCalls),
                ]
            } else {
                vec![
                    ModelStreamChunk::TextDelta("done".into()),
                    ModelStreamChunk::Finished(ModelFinishReason::Stop),
                ]
            };
            Ok(stream::iter(chunks.into_iter().map(Ok)).boxed())
        }
    }

    cx.executor().allow_parking();
    let workspace = tempfile::tempdir().expect("workspace");
    let data = tempfile::tempdir().expect("data");
    let file_path = workspace.path().join("a.rs");
    std::fs::write(&file_path, "line 1\nold line\nline 3\n").expect("seed file");
    let canonical_root = workspace.path().canonicalize().expect("canonical root");
    let canonical_file = file_path.canonicalize().expect("canonical file");

    let ledger = Arc::new(
        agent_changes::ledger::Ledger::open(data.path().join("ledger")).expect("ledger"),
    );
    let restored = agent_changes::disk_backend::DiskBackend::load(&ledger).expect("load");
    let backend = cx
        .update(|cx| {
            agent_changes::disk_backend::DiskBackend::new(
                ledger,
                restored,
                Rc::new(Resolver(canonical_root.clone())),
                cx,
            )
        })
        .expect("backend");
    let tracker = cx.new(|_| agent_changes::AgentChangeTracker::new(Rc::new(backend)));
    let profile_id = AgentProfileId::new_static("native-deepseek");
    let session = agent_changes::SessionKey {
        session_id: "sess-native-hunk".into(),
        provider: profile_id.clone(),
        label: "DeepSeek".into(),
    };
    let worktrees: Vec<Arc<Path>> = vec![canonical_root.clone().into()];
    tracker
        .update(cx, |tracker, cx| {
            tracker.begin_turn(session.clone(), &worktrees, cx)
        })
        .await
        .expect("begin turn");

    let (broker, mut approvals, captures) = agent_permissions::PermissionBroker::with_baseline_bridge();
    let broker = Arc::new(
        broker
            .with_allowlist(&canonical_root, &data.path().join("allowlist.db"))
            .expect("allowlist"),
    );
    let expected_session = session.clone();
    let _bridge = cx.update(|cx| {
        agent_permissions::run_baseline_bridge(
            captures,
            tracker.clone(),
            move |request: &PermissionRequest| {
                (request.session_id == expected_session.session_id.as_ref()
                    && request.provider == expected_session.provider)
                    .then(|| expected_session.clone())
            },
            cx,
        )
    });

    // Ask mode denies the edit without modifying disk.
    let ask_agent = NativeReactLoop::new(
        Arc::new(HunkModel(Mutex::new(0))),
        [Arc::new(DiskEditTool) as Arc<dyn AgentTool>],
    )
    .expect("native agent");
    let (_steering, steering) = tokio::sync::mpsc::channel(1);
    let (_perm, perm_rx) = tokio::sync::watch::channel(PermissionMode::Ask);
    let mut ask_req = request(PermissionMode::Ask);
    ask_req.cwd = canonical_root.display().to_string();
    let ask_events = ask_agent
        .execute_run(
            profile_id.clone(),
            ask_req,
            Arc::new(SessionEnvironment::default()),
            RunControls {
                request_input: Box::new(|_| panic!("permissions must use PermissionGate")),
                steering,
                interrupt: CancellationToken::new(),
                permission: perm_rx,
                mode: agent_spi::fixed_agent_mode(agent_spi::AgentMode::Ask),
                permission_gate: Some(broker.clone()),
                session_id: "sess-native-hunk".into(),
                trusted: true,
            },
        )
        .await
        .expect("ask run")
        .try_collect::<Vec<_>>()
        .await
        .expect("ask events");
    assert!(ask_events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolResult { id, is_error: true, .. } if id == "native-edit-1"
    )));
    assert_eq!(
        std::fs::read_to_string(&canonical_file).expect("read"),
        "line 1\nold line\nline 3\n"
    );

    // Edit mode captures L1 baseline before allowing, then records the write to build the hunk.
    let edit_agent = NativeReactLoop::new(
        Arc::new(HunkModel(Mutex::new(0))),
        [Arc::new(DiskEditTool) as Arc<dyn AgentTool>],
    )
    .expect("native agent");
    let (_steering, steering) = tokio::sync::mpsc::channel(1);
    let (_perm, perm_rx) = tokio::sync::watch::channel(PermissionMode::Ask);
    let mut edit_req = request(PermissionMode::Ask);
    edit_req.cwd = canonical_root.display().to_string();
    let edit_events = edit_agent
        .execute_run(
            profile_id,
            edit_req,
            Arc::new(SessionEnvironment::default()),
            RunControls {
                request_input: Box::new(|_| panic!("permissions must use PermissionGate")),
                steering,
                interrupt: CancellationToken::new(),
                permission: perm_rx,
                mode: agent_spi::fixed_agent_mode(agent_spi::AgentMode::Edit),
                permission_gate: Some(broker.clone()),
                session_id: "sess-native-hunk".into(),
                trusted: true,
            },
        )
        .await
        .expect("edit run")
        .try_collect::<Vec<_>>()
        .await
        .expect("edit events");
    assert!(approvals.try_recv().is_err(), "in-workspace edit auto-allows after baseline");

    let mut transcript = Vec::new();
    plugin_agent_fake::Transcript::record(&mut transcript, &edit_events).expect("record");
    let replayed = plugin_agent_fake::Transcript::replay(transcript.as_slice()).expect("replay");
    let tool_use_id = replayed
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolCall {
                id,
                call: ToolCall::EditFile { .. },
            } => Some(id.clone()),
            _ => None,
        })
        .expect("replayed EditFile tool call");
    assert_eq!(tool_use_id, "native-edit-1");

    tracker.update(cx, |tracker, cx| {
        tracker.record_agent_write(&session, &canonical_file, Some(&tool_use_id), cx);
    });
    cx.executor().run_until_parked();

    let hunks = tracker.read_with(cx, |tracker, cx| {
        tracker.hunks(agent_changes::HunkFilter::Session(session.clone()), cx)
    });
    assert_eq!(hunks.len(), 1, "expected 1 pending hunk: {hunks:?}");
    assert_eq!(hunks[0].status, agent_changes::HunkStatus::Pending);
    assert_eq!(hunks[0].baseline_source, agent_changes::BaselineSource::PreWrite);
    assert_eq!(hunks[0].additions, 1);
    assert_eq!(hunks[0].deletions, 1);
    assert_eq!(
        hunks[0].baseline_range,
        text::Point::new(1, 0)..text::Point::new(2, 0)
    );
}
