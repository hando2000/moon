use std::{
    collections::VecDeque,
    sync::{Mutex, atomic::AtomicUsize, atomic::Ordering},
};

use agent_spi::{
    ActiveSandbox, Addition, CancellationToken, FakePermissionGate, Model, PermissionDecision,
    PieceId, PieceOutcome, SandboxCapabilities,
};
use serde_json::{Value, json};

use super::*;

/// Replies with one scripted list of chunks per request.
#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Result<Vec<Result<ModelStreamChunk>>>>>,
    requests: Mutex<Vec<ModelCompletionRequest>>,
}

impl Script {
    fn new(replies: impl IntoIterator<Item = Vec<ModelStreamChunk>>) -> Arc<Self> {
        let script = Self::default();
        for reply in replies {
            script.push(Ok(reply.into_iter().map(Ok).collect()));
        }
        Arc::new(script)
    }

    fn push(&self, reply: Result<Vec<Result<ModelStreamChunk>>>) {
        self.replies.lock().expect("replies").push_back(reply);
    }

    fn sent(&self, request: usize) -> Vec<ModelMessage> {
        self.requests.lock().expect("requests")[request]
            .messages
            .clone()
    }

    fn count(&self) -> usize {
        self.requests.lock().expect("requests").len()
    }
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
        self.requests.lock().expect("requests").push(request);
        let reply = self
            .replies
            .lock()
            .expect("replies")
            .pop_front()
            .ok_or_else(|| anyhow!("the script has no reply left"))??;
        Ok(stream::iter(reply).boxed())
    }
}

fn call(id: impl Into<String>, name: &str, input: Value) -> Vec<ModelStreamChunk> {
    vec![
        ModelStreamChunk::ToolCall(ModelToolCall {
            id: id.into(),
            name: name.into(),
            input,
        }),
        ModelStreamChunk::Finished(ModelFinishReason::ToolCalls),
    ]
}

fn say(text: &str) -> Vec<ModelStreamChunk> {
    vec![
        ModelStreamChunk::TextDelta(text.into()),
        ModelStreamChunk::Finished(ModelFinishReason::Stop),
    ]
}

/// Returns its `output` input, as an error when `fails` is set.
struct EchoTool;

#[async_trait]
impl AgentTool for EchoTool {
    fn definition(&self) -> ModelToolDefinition {
        ModelToolDefinition {
            name: "echo".into(),
            description: "Echo".into(),
            input_schema: json!({"type":"object"}),
        }
    }

    fn required_permission(&self) -> ToolPermissionRequirement {
        ToolPermissionRequirement::Read
    }

    fn describe(&self, input: &Value) -> ToolCall {
        match input["command"].as_str() {
            Some(command) => ToolCall::Exec {
                command: command.into(),
            },
            None => ToolCall::Search {
                pattern: "x".into(),
                path: None,
            },
        }
    }

    async fn execute(&self, input: Value, context: &ToolExecutionContext) -> Result<String> {
        if input["hang"] == true {
            context.cancellation.cancel();
            futures::future::pending::<()>().await;
        }
        let output = input["output"].as_str().unwrap_or("ok").to_string();
        if input["fails"] == true {
            bail!(output);
        }
        Ok(output)
    }
}

#[derive(Clone, Copy)]
enum Behavior {
    Add(&'static str),
    Hang,
    Fail,
}

struct TestPiece(&'static str, Behavior);

#[async_trait]
impl ResultTransform for TestPiece {
    fn id(&self) -> PieceId {
        self.0.into()
    }

    fn applies_to(&self, _: &ToolCall) -> bool {
        true
    }

    async fn transform(
        &self,
        _: &TransformContext,
        _: &ToolCall,
        _: &ToolResult,
    ) -> Result<Option<Addition>> {
        match self.1 {
            Behavior::Add(text) => Ok(Some(Addition {
                title: "Test".into(),
                text: text.into(),
            })),
            Behavior::Hang => futures::future::pending().await,
            Behavior::Fail => bail!("broken piece"),
        }
    }
}

struct Turn {
    permission: PermissionMode,
    gate: Option<Arc<FakePermissionGate>>,
    pieces: Vec<Arc<dyn ResultTransform>>,
    ephemeral: bool,
}

impl Default for Turn {
    fn default() -> Self {
        Self {
            permission: PermissionMode::AcceptEdits,
            gate: None,
            pieces: Vec::new(),
            ephemeral: false,
        }
    }
}

impl Turn {
    async fn run(self, agent: &NativeReactLoop, prompt: &str) -> Vec<AgentEvent> {
        let (_steering, steering) = tokio::sync::mpsc::channel(1);
        let (_permissions, permission) = tokio::sync::watch::channel(self.permission);
        let environment = SessionEnvironment {
            pieces: self.pieces,
            ..Default::default()
        };
        let events = agent
            .execute_run(
                AgentProfileId::new_static("native-turn-test"),
                RunRequest {
                    prompt: prompt.into(),
                    model: None,
                    reasoning: None,
                    model_options: Default::default(),
                    cwd: "/workspace".into(),
                    permission: self.permission,
                    resume: None,
                    fork: None,
                    attachments: Vec::new(),
                    skills: Vec::new(),
                    auto_compact_tokens: None,
                    agent_options: Default::default(),
                    drop_prompt: None,
                    ephemeral: self.ephemeral,
                    profile: None,
                },
                Arc::new(environment),
                RunControls {
                    request_input: Box::new(|_| panic!("permissions must use PermissionGate")),
                    steering,
                    interrupt: CancellationToken::new(),
                    permission,
                    mode: agent_spi::fixed_agent_mode(agent_spi::AgentMode::Edit),
                    permission_gate: self
                        .gate
                        .map(|gate| gate as Arc<dyn agent_spi::PermissionGate>),
                    session_id: "turn-test".into(),
                    trusted: true,
                },
            )
            .await
            .expect("run starts")
            .collect::<Vec<_>>()
            .await;
        events
            .into_iter()
            .map(|event| event.expect("event"))
            .collect()
    }
}

/// Every turn reports exactly one record, right before its end.
fn ending(events: &[AgentEvent]) -> (&TurnRecord, DoneStatus) {
    let records = events
        .iter()
        .filter(|event| matches!(event, AgentEvent::TurnRecorded { .. }))
        .count();
    assert_eq!(records, 1, "{events:?}");
    match events {
        [
            ..,
            AgentEvent::TurnRecorded { record },
            AgentEvent::Done { status, .. },
        ] => (record, *status),
        _ => panic!("the record must come right before the end: {events:?}"),
    }
}

fn results(messages: &[ModelMessage]) -> Vec<(&str, &str, bool)> {
    messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::ToolResult {
                call_id,
                content,
                is_error,
            } => Some((call_id.as_str(), content.as_str(), *is_error)),
            _ => None,
        })
        .collect()
}

/// The rules DeepSeek and OpenAI apply: each call is answered once, before anything else.
fn assert_provider_accepts(messages: &[ModelMessage]) {
    let mut open = Vec::<String>::new();
    for message in messages {
        match message {
            ModelMessage::ToolResult { call_id, .. } => {
                let index = open
                    .iter()
                    .position(|id| id == call_id)
                    .unwrap_or_else(|| panic!("{call_id} answers no open call: {messages:?}"));
                open.remove(index);
            }
            message => {
                assert!(open.is_empty(), "unanswered calls {open:?}: {messages:?}");
                if let ModelMessage::Assistant { tool_calls, .. } = message {
                    open.extend(tool_calls.iter().map(|call| call.id.clone()));
                }
            }
        }
    }
    assert!(open.is_empty(), "unanswered calls {open:?}: {messages:?}");
}

fn echo_loop(script: &Arc<Script>) -> NativeReactLoop {
    NativeReactLoop::new(script.clone(), [Arc::new(EchoTool) as Arc<dyn AgentTool>])
        .expect("native loop")
}

#[gpui::test]
async fn a_long_task_stops_at_its_budget_and_the_next_prompt_continues_it(
    cx: &gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let script = Script::new(
        (0..20)
            .map(|step| {
                call(
                    format!("call-{step}"),
                    "echo",
                    json!({"output": format!("result {step}")}),
                )
            })
            .chain([say("All done")]),
    );
    let agent = echo_loop(&script).with_max_steps(12);
    let events = Turn::default().run(&agent, "Do the long task").await;
    let (record, status) = ending(&events);
    assert_eq!(status, DoneStatus::Completed);
    assert_eq!(record.outcome, TurnOutcome::Budget);
    assert_eq!((record.steps, record.tools.len()), (12, 12));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentEvent::StepBudgetReached { steps: 12 }))
    );

    let events = Turn::default().run(&agent, "Continue").await;
    let (record, status) = ending(&events);
    assert_eq!(status, DoneStatus::Completed);
    assert_eq!(record.outcome, TurnOutcome::Completed);
    assert_eq!(record.steps, 9);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AgentEvent::StepBudgetReached { .. }))
    );
    let messages = script.sent(20);
    assert_provider_accepts(&messages);
    assert_eq!(
        results(&messages)
            .iter()
            .map(|(_, content, _)| content.to_string())
            .collect::<Vec<_>>(),
        (0..20)
            .map(|step| format!("result {step}"))
            .collect::<Vec<_>>()
    );
}

#[gpui::test]
async fn without_pieces_the_model_sees_the_tools_exact_output(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let raw = "  a.rs:1: đường\r\n\n\ttrailing \n\n";
    let expected = [("c", raw, false)];
    for pieces in [
        vec![],
        vec![Arc::new(TestPiece("hangs", Behavior::Hang)) as Arc<dyn ResultTransform>],
        vec![Arc::new(TestPiece("fails", Behavior::Fail)) as Arc<dyn ResultTransform>],
    ] {
        let script = Script::new([call("c", "echo", json!({"output": raw})), say("ok")]);
        let has_pieces = !pieces.is_empty();
        let events = Turn {
            pieces,
            ..Turn::default()
        }
        .run(&echo_loop(&script), "go")
        .await;
        assert_eq!(results(&script.sent(1)), expected);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AgentEvent::ToolAnnotated { .. }))
        );
        let runs = &ending(&events).0.tools[0].pieces;
        assert_eq!(runs.len(), usize::from(has_pieces));
        if let [run] = runs.as_slice() {
            let expected = if run.piece == PieceId::from("hangs") {
                PieceOutcome::TimedOut
            } else {
                PieceOutcome::Failed
            };
            assert_eq!(run.outcome, expected);
        }
    }
}

#[gpui::test]
async fn additions_follow_the_raw_result_without_secrets(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let script = Script::new([call("c", "echo", json!({"output": "raw"})), say("ok")]);
    let events = Turn {
        pieces: vec![Arc::new(TestPiece(
            "adds",
            Behavior::Add("Authorization: Bearer private-marker"),
        ))],
        ..Turn::default()
    }
    .run(&echo_loop(&script), "go")
    .await;
    assert_eq!(
        results(&script.sent(1)),
        [(
            "c",
            "raw\n\n[added by Moon: Test]\nAuthorization: Bearer [REDACTED]",
            false
        )]
    );
    let position = events
        .iter()
        .position(|event| {
            matches!(event, AgentEvent::ToolResult { output: Some(output), .. } if output == "raw")
        })
        .expect("the chat keeps the raw output");
    assert!(matches!(
        &events[position + 1],
        AgentEvent::ToolAnnotated { id, annotations } if id == "c" && annotations.len() == 1
    ));
    assert!(!format!("{events:?}").contains("private-marker"));
    let (record, _) = ending(&events);
    assert_eq!(record.pieces, [PieceId::from("adds")]);
    assert_eq!(record.tools[0].pieces[0].outcome, PieceOutcome::Applied);
}

#[gpui::test]
async fn stopping_during_a_tool_keeps_a_history_the_provider_accepts(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let mut batch = call("first", "echo", json!({}));
    batch.insert(
        1,
        ModelStreamChunk::ToolCall(ModelToolCall {
            id: "second".into(),
            name: "echo".into(),
            input: json!({"hang": true}),
        }),
    );
    batch.insert(
        2,
        ModelStreamChunk::ToolCall(ModelToolCall {
            id: "third".into(),
            name: "echo".into(),
            input: json!({}),
        }),
    );
    let script = Script::new([batch, say("Continuing")]);
    let agent = echo_loop(&script);
    let events = Turn::default().run(&agent, "go").await;
    let (record, status) = ending(&events);
    assert_eq!(status, DoneStatus::Interrupted);
    assert_eq!(record.outcome, TurnOutcome::Stopped);

    Turn::default().run(&agent, "continue").await;
    let messages = script.sent(1);
    assert_provider_accepts(&messages);
    let results = results(&messages);
    assert_eq!(results[0], ("first", "ok", false));
    for (_, content, is_error) in &results[1..] {
        assert!(content.starts_with("Interrupted") && *is_error);
    }
    assert_eq!(results.len(), 3);
}

#[gpui::test]
async fn a_broken_stream_keeps_history_and_a_rejected_request_does_not(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let script = Script::new([say("Hello")]);
    script.push(Ok(vec![
        Ok(ModelStreamChunk::TextDelta("Half a rep".into())),
        Err(anyhow!("connection lost")),
    ]));
    script.push(Err(RequestRejected {
        provider: "Test",
        status: 400,
    }
    .into()));
    script.push(Err(anyhow!("server unavailable")));
    script.push(Ok(say("Back").into_iter().map(Ok).collect()));
    let agent = echo_loop(&script);
    for (prompt, status, outcome) in [
        ("one", DoneStatus::Completed, TurnOutcome::Completed),
        ("two", DoneStatus::Errored, TurnOutcome::Error),
        ("too long", DoneStatus::Errored, TurnOutcome::Error),
        ("three", DoneStatus::Errored, TurnOutcome::Error),
        ("four", DoneStatus::Completed, TurnOutcome::Completed),
    ] {
        let events = Turn::default().run(&agent, prompt).await;
        let (record, actual) = ending(&events);
        assert_eq!((actual, record.outcome), (status, outcome), "{prompt}");
    }
    let messages = script.sent(4);
    assert_provider_accepts(&messages);
    let text = format!("{messages:?}");
    for kept in ["one", "Hello", "two", "Half a rep", "three", "four"] {
        assert!(text.contains(kept), "{kept} is missing: {text}");
    }
    assert!(!text.contains("too long"), "{text}");
}

fn refuse(script: &Script) {
    script.push(Err(RequestRejected {
        provider: "Test",
        status: 400,
    }
    .into()));
}

#[gpui::test]
async fn a_late_refusal_keeps_what_the_turn_did(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let script = Script::new([
        say("Hello"),
        call("first", "echo", json!({"output": "read"})),
        call("second", "echo", json!({"output": "too much"})),
    ]);
    refuse(&script);
    script.push(Ok(say("Going on").into_iter().map(Ok).collect()));
    let agent = echo_loop(&script);
    Turn::default().run(&agent, "one").await;
    let events = Turn::default().run(&agent, "two").await;
    assert_eq!(ending(&events).1, DoneStatus::Errored);

    let events = Turn::default().run(&agent, "three").await;
    assert_eq!(ending(&events).1, DoneStatus::Completed);
    let messages = script.sent(4);
    assert_provider_accepts(&messages);
    let text = format!("{messages:?}");
    for kept in ["one", "Hello", "two", "three"] {
        assert!(text.contains(kept), "{kept} is missing: {text}");
    }
    let results = results(&messages);
    assert_eq!(results[0], ("first", "read", false));
    assert_eq!((results[1].0, results[1].2), ("second", true));
    assert!(results[1].1.contains("refused"), "{results:?}");
}

#[gpui::test]
async fn a_chat_whose_history_is_refused_goes_on_without_it(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let script = Script::new([say("Hello"), say("Again")]);
    let agent = echo_loop(&script);
    Turn::default().run(&agent, "one").await;
    Turn::default().run(&agent, "two").await;

    // The first refusal can be the new prompt's fault, so nothing is dropped for it.
    refuse(&script);
    let events = Turn::default().run(&agent, "three").await;
    assert_eq!(ending(&events).1, DoneStatus::Errored);
    assert_eq!(script.count(), 3);

    // Whatever is left out, this prompt is refused, so the history comes back.
    for _ in 0..4 {
        refuse(&script);
    }
    let events = Turn::default().run(&agent, "too long").await;
    assert_eq!(ending(&events).1, DoneStatus::Errored);
    assert_eq!(script.count(), 7);
    assert_eq!(script.sent(6).len(), 1);

    for _ in 0..3 {
        refuse(&script);
    }
    script.push(Ok(say("Fresh").into_iter().map(Ok).collect()));
    let events = Turn::default().run(&agent, "four").await;
    assert_eq!(ending(&events).1, DoneStatus::Completed);
    assert!(format!("{:?}", script.sent(7)).contains("Again"));
    let said = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    assert!(said.contains("left out"), "{said}");

    script.push(Ok(say("Fine").into_iter().map(Ok).collect()));
    Turn::default().run(&agent, "five").await;
    let messages = script.sent(11);
    assert_provider_accepts(&messages);
    assert!(
        matches!(&messages[0], ModelMessage::User(prompt) if prompt == "four"),
        "{messages:?}"
    );
    assert_eq!(messages.len(), 3);
}

#[gpui::test]
async fn usage_comes_from_the_provider_or_is_marked_as_estimated(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let usage = |input, output| {
        ModelStreamChunk::Usage(TokenUsage {
            input,
            cached_input: input / 2,
            output,
            source: UsageSource::Provider,
        })
    };
    let mut first = call("c", "echo", json!({}));
    first.push(usage(100, 10));
    let mut second = say("ok");
    // Running totals: only the last report of a request counts.
    second.insert(0, usage(200, 1));
    second.push(usage(200, 20));
    let events = Turn::default()
        .run(&echo_loop(&Script::new([first, second])), "go")
        .await;
    assert_eq!(
        ending(&events).0.usage,
        TokenUsage {
            input: 300,
            cached_input: 150,
            output: 30,
            source: UsageSource::Provider,
        }
    );

    let events = Turn::default()
        .run(&echo_loop(&Script::new([say("12345678")])), "go")
        .await;
    let usage = ending(&events).0.usage;
    assert_eq!((usage.output, usage.source), (2, UsageSource::Estimated));
    assert!(usage.input > 0);
}

#[gpui::test]
async fn three_failed_checks_in_a_row_stop_the_turn(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let check = |id: &str, fails: bool| {
        call(
            id,
            "echo",
            json!({"command": "cargo check", "fails": fails, "output": "result"}),
        )
    };
    let other = call("other", "echo", json!({"command": "ls", "fails": true}));
    let script = Script::new([
        check("a", true),
        check("b", true),
        check("c", false),
        check("d", true),
        other,
        check("e", true),
        check("f", true),
        say("Trying again"),
    ]);
    let agent = echo_loop(&script);
    let events = Turn::default().run(&agent, "fix it").await;
    let (record, status) = ending(&events);
    assert_eq!(status, DoneStatus::Completed);
    assert_eq!(record.outcome, TurnOutcome::Stopped);
    assert_eq!(record.check_passed, Some(false));
    assert_eq!(script.count(), 7);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::TextDelta { text } if text.contains("3 checks in a row failed")
    )));
    Turn::default().run(&agent, "go on").await;
    let messages = script.sent(7);
    assert_provider_accepts(&messages);
    assert_eq!(results(&messages).len(), 7);
}

#[gpui::test]
async fn an_open_chat_follows_the_self_fix_setting(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let check = || {
        call(
            "check",
            "echo",
            json!({"command": "cargo check", "fails": true, "output": "result"}),
        )
    };
    let script = Script::new([say("Hello"), check(), say("Not reached")]);
    let live = Arc::new(LiveSettings::default());
    let agent = echo_loop(&script).with_live_settings(live.clone());
    Turn::default().run(&agent, "hello").await;
    live.apply(&NativeAgentSettingsContent {
        max_failed_checks: Some(1),
        ..Default::default()
    });
    let events = Turn::default().run(&agent, "fix it").await;
    assert_eq!(ending(&events).0.outcome, TurnOutcome::Stopped);
    assert_eq!(script.count(), 2);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::TextDelta { text } if text.contains("because a check failed")
    )));
    assert!(
        format!("{:?}", script.sent(1)).contains("Hello"),
        "the chat keeps its history"
    );
}

#[test]
fn turning_the_sandbox_off_reports_no_confinement_at_once() {
    let live = Arc::new(LiveSettings::default());
    let sandbox = OsSandbox::new("/project".into()).with_live_settings(live.clone());
    let set = |enabled| {
        live.apply(&NativeAgentSettingsContent {
            sandbox_commands: enabled,
            ..Default::default()
        })
    };
    assert_eq!(sandbox.capabilities(), agent_sandbox::capabilities());
    set(Some(false));
    assert_eq!(sandbox.capabilities(), SandboxCapabilities::Unavailable);
    set(None);
    assert_eq!(sandbox.capabilities(), agent_sandbox::capabilities());
}

/// Reports which of its two forms ran a command.
struct TestSandbox {
    contained: bool,
    opened: Arc<AtomicUsize>,
}

#[async_trait]
impl SandboxProvider for TestSandbox {
    fn id(&self) -> &str {
        if self.contained { "contained" } else { "host" }
    }

    fn capabilities(&self) -> SandboxCapabilities {
        if self.contained {
            SandboxCapabilities::FilesystemAndNetwork
        } else {
            SandboxCapabilities::Unavailable
        }
    }

    fn unconfined(&self) -> Option<Arc<dyn SandboxProvider>> {
        Some(Arc::new(TestSandbox {
            contained: false,
            opened: self.opened.clone(),
        }))
    }

    async fn open(&self, _: &Path, _: &CancellationToken) -> Result<Arc<dyn ActiveSandbox>> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        bail!("ran in {}", self.id())
    }
}

struct RunTool;

#[async_trait]
impl AgentTool for RunTool {
    fn definition(&self) -> ModelToolDefinition {
        ModelToolDefinition {
            name: "run".into(),
            description: "Run".into(),
            input_schema: json!({"type":"object"}),
        }
    }

    fn required_permission(&self) -> ToolPermissionRequirement {
        ToolPermissionRequirement::Execute
    }

    fn describe(&self, _: &Value) -> ToolCall {
        ToolCall::Exec {
            command: "make".into(),
        }
    }

    fn runs_commands_in_sandbox(&self) -> bool {
        true
    }

    fn requests_unconfined(&self, input: &Value) -> bool {
        input["outside"] == true
    }

    async fn execute(&self, _: Value, context: &ToolExecutionContext) -> Result<String> {
        context.open_sandbox().await?;
        Ok(String::new())
    }
}

#[gpui::test]
async fn commands_leave_the_sandbox_only_after_a_decision(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    use PermissionDecision::AllowOnce;
    let deny = || PermissionDecision::Deny { reason: None };
    // Sandbox available, asks to leave it, mode, decision; then flag shown, where it ran.
    for (available, outside, permission, decision, asked_contained, ran) in [
        (
            true,
            false,
            PermissionMode::AcceptEdits,
            AllowOnce,
            Some(true),
            Some("contained"),
        ),
        (
            true,
            true,
            PermissionMode::AcceptEdits,
            AllowOnce,
            Some(false),
            Some("host"),
        ),
        (
            true,
            true,
            PermissionMode::AcceptEdits,
            deny(),
            Some(false),
            None,
        ),
        (
            false,
            false,
            PermissionMode::AcceptEdits,
            AllowOnce,
            Some(false),
            Some("host"),
        ),
        (
            false,
            false,
            PermissionMode::AcceptEdits,
            deny(),
            Some(false),
            None,
        ),
        (
            true,
            false,
            PermissionMode::FullAccess,
            deny(),
            None,
            Some("contained"),
        ),
        (
            true,
            true,
            PermissionMode::FullAccess,
            deny(),
            None,
            Some("host"),
        ),
        (true, false, PermissionMode::ReadOnly, AllowOnce, None, None),
        (false, false, PermissionMode::DontAsk, AllowOnce, None, None),
    ] {
        let case = format!("{available} {outside} {permission:?} {decision:?}");
        let opened = Arc::new(AtomicUsize::new(0));
        let sandbox = Arc::new(TestSandbox {
            contained: available,
            opened: opened.clone(),
        });
        let script = Script::new([call("c", "run", json!({"outside": outside})), say("ok")]);
        let gate = Arc::new(FakePermissionGate::new([decision]));
        let agent = NativeReactLoop::new(script.clone(), [Arc::new(RunTool) as Arc<dyn AgentTool>])
            .expect("native loop")
            .with_sandbox(Arc::new(SandboxSelection::new(sandbox)));
        let events = Turn {
            permission,
            gate: Some(gate.clone()),
            ..Turn::default()
        }
        .run(&agent, "go")
        .await;

        let requests = gate.requests();
        assert_eq!(
            requests.first().map(|(request, _)| request.contained),
            asked_contained,
            "{case}"
        );
        if let Some((request, _)) = requests.first() {
            let PermissionKind::Exec { command, argv } = &request.kind else {
                panic!("{case}: {request:?}");
            };
            assert_eq!(command, "make");
            // A rule saved for `make` must not allow it outside the sandbox.
            assert_eq!(argv.is_some(), !request.contained, "{case}");
        }
        let messages = script.sent(1);
        let (_, content, _) = results(&messages)[0];
        match ran {
            Some(place) => assert_eq!(content, format!("ran in {place}"), "{case}"),
            None => assert_eq!(content, "Tool permission denied", "{case}"),
        }
        assert_eq!(opened.load(Ordering::SeqCst), usize::from(ran.is_some()));
        assert_eq!(
            ending(&events).0.tools[0].sandboxed,
            ran.map(|place| place == "contained"),
            "{case}"
        );
    }
}

#[gpui::test]
async fn an_ephemeral_turn_leaves_no_history(cx: &gpui::TestAppContext) {
    cx.executor().allow_parking();
    let script = Script::new([say("one"), say("two")]);
    let agent = echo_loop(&script);
    Turn {
        ephemeral: true,
        ..Turn::default()
    }
    .run(&agent, "private")
    .await;
    Turn::default().run(&agent, "next").await;
    assert_eq!(script.sent(1).len(), 1);
}
