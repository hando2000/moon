use std::{
    collections::{BTreeMap, HashSet},
    iter,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use agent_spi::{
    AgentEvent, AgentLoop, AgentMiddleware, AgentProfileId, AgentTool, DoneStatus, HarnessError,
    LoopCapabilities, MiddlewareDecision, ModelCompletionRequest, ModelFinishReason, ModelMessage,
    ModelProvider, ModelStreamChunk, ModelToolCall, ModelToolDefinition, PendingToolCall,
    PermissionKind, PermissionMode, PermissionRequest, PieceRun, ResultTransform, RunControls,
    RunRequest, SandboxProvider, SandboxSelection, SessionEnvironment, SteeringMode, StepContext,
    TokenUsage, ToolCall, ToolDiff, ToolEvent, ToolExecutionContext, ToolPermissionRequirement,
    ToolResult, TransformContext, TurnEnvelope, TurnOutcome, TurnRecord, TurnSettings, UsageSource,
    apply_transforms, decision_without_gate, estimate_tokens,
};
use anyhow::{Result, anyhow, bail};
use gpui::App;
use moon_kernel::{KernelError, Plugin, PluginId};
use util::redact::{redact_command, redact_secrets};

use native_agent_settings::{
    ConfiguredNativeAgentPlugin, LiveSettings, NATIVE_AGENT_SETTINGS_PLUGIN_ID,
    NativeAgentSettingsPlugin, process_environment,
};
pub use native_agent_settings::{
    NativeAgentProvider, NativeAgentSettingsContent, NativeAgentToolLoop,
};

mod deepseek;
mod native_agent_settings;
mod probe;
mod profile;
mod programmatic;
mod sandbox;
use async_trait::async_trait;
pub use deepseek::DeepSeekProvider;
use futures::{
    FutureExt as _, SinkExt as _, StreamExt as _,
    channel::mpsc,
    stream::{self, BoxStream},
};
pub use profile::NativeAgentPlugin;
pub use programmatic::{PROGRAMMATIC_TOOL_LOOP_ID, ProgrammaticToolLoop};
pub use sandbox::{
    DevContainerSandbox, LocalHostSandbox, OsSandbox, ReadSandboxFile, RemoteSshSandbox,
    WorktreeJailedSandbox,
};

pub const NATIVE_REACT_LOOP_ID: &str = "native-react";

pub(crate) const NATIVE_AGENT_PLUGIN_ID: PluginId = PluginId::new_static("moon.agent.native");

/// Starts the native agent, which is available while its provider has an API key and restarts
/// with the new configuration whenever its `native_agent` settings change.
pub fn init(cx: &mut App) -> Result<()> {
    let kernel = moon_kernel::init(cx);
    if kernel.is_active(&NATIVE_AGENT_SETTINGS_PLUGIN_ID) {
        return Ok(());
    }
    agent_spi::ensure_agent_registry(cx);
    agent_pieces::init(cx)?;
    // The first check starts processes, so have the answer ready before a chat needs it.
    cx.background_executor()
        .spawn(async {
            agent_sandbox::capabilities();
        })
        .detach();
    let environment = process_environment();
    let credential_store = Arc::new(moon_credentials::KeychainStore);
    let live = Arc::new(LiveSettings::default());
    for plugin in [
        Arc::new(ConfiguredNativeAgentPlugin {
            environment: environment.clone(),
            credential_store: credential_store.clone(),
            live: live.clone(),
        }) as Arc<dyn Plugin>,
        Arc::new(NativeAgentSettingsPlugin {
            environment,
            credential_store,
            live,
        }),
    ] {
        match kernel.register_arc(plugin) {
            Ok(()) | Err(KernelError::DuplicatePlugin { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }
    kernel.activate_plugin(&NATIVE_AGENT_SETTINGS_PLUGIN_ID, cx)?;
    Ok(())
}

const MAX_TOOLS_PER_STEP: usize = 32;
const PIECE_DEADLINE: Duration = Duration::from_millis(150);
/// How long to wait for a usage report once the model has finished.
const USAGE_GRACE: Duration = Duration::from_secs(5);

/// The provider refused a request because of what it contains, so sending the same messages again
/// would fail again.
#[derive(Debug)]
pub struct RequestRejected {
    pub provider: &'static str,
    pub status: u16,
}

impl std::fmt::Display for RequestRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} request failed (HTTP {})",
            self.provider, self.status
        )
    }
}

impl std::error::Error for RequestRejected {}

/// A native loop that can start a fresh conversation sharing its model, tools, and sandbox.
pub trait NativeAgentLoop: AgentLoop + Sized {
    fn new_session(&self) -> Self;
}

pub struct NativeReactLoop(NativeLoopCore);

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoopMode {
    React,
    Programmatic,
}

struct NativeLoopCore {
    provider: Arc<dyn ModelProvider>,
    tools: Arc<BTreeMap<String, RegisteredTool>>,
    sandbox_selection: Option<Arc<SandboxSelection>>,
    history: Arc<tokio::sync::Mutex<History>>,
    max_steps: u32,
    default_model: Option<String>,
    live: Arc<LiveSettings>,
}

#[derive(Clone)]
struct RegisteredTool {
    definition: ModelToolDefinition,
    implementation: Arc<dyn AgentTool>,
}

impl NativeReactLoop {
    pub fn new(
        provider: Arc<dyn ModelProvider>,
        tools: impl IntoIterator<Item = Arc<dyn AgentTool>>,
    ) -> Result<Self> {
        NativeLoopCore::new(provider, tools).map(Self)
    }

    pub fn new_session(&self) -> Self {
        Self(self.0.new_session())
    }

    pub fn with_sandbox(self, selection: Arc<SandboxSelection>) -> Self {
        Self(self.0.with_sandbox(selection))
    }

    pub fn with_max_steps(self, max_steps: u32) -> Self {
        Self(self.0.with_max_steps(max_steps))
    }

    /// Names the model the provider uses when a turn asks for none, for the turn's record.
    pub fn with_default_model(self, model: String) -> Self {
        Self(self.0.with_default_model(model))
    }

    pub(crate) fn with_live_settings(self, live: Arc<LiveSettings>) -> Self {
        Self(self.0.with_live_settings(live))
    }
}

impl NativeAgentLoop for NativeReactLoop {
    fn new_session(&self) -> Self {
        NativeReactLoop::new_session(self)
    }
}

#[async_trait]
impl AgentLoop for NativeReactLoop {
    fn loop_id(&self) -> &str {
        NATIVE_REACT_LOOP_ID
    }

    fn default_sandbox(&self, working_directory: &Path) -> Option<Arc<dyn SandboxProvider>> {
        Some(self.0.default_sandbox(working_directory))
    }

    fn capabilities(&self) -> LoopCapabilities {
        NativeLoopCore::capabilities()
    }

    async fn execute_run(
        &self,
        profile_id: AgentProfileId,
        request: RunRequest,
        environment: Arc<SessionEnvironment>,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        self.0
            .execute_run(LoopMode::React, profile_id, request, environment, controls)
            .await
    }
}

impl NativeLoopCore {
    fn new(
        provider: Arc<dyn ModelProvider>,
        tools: impl IntoIterator<Item = Arc<dyn AgentTool>>,
    ) -> Result<Self> {
        let mut registered = BTreeMap::new();
        for implementation in tools {
            let definition = implementation.definition();
            if registered
                .insert(
                    definition.name.clone(),
                    RegisteredTool {
                        definition,
                        implementation,
                    },
                )
                .is_some()
            {
                bail!("duplicate native agent tool");
            }
        }
        Ok(Self {
            provider,
            tools: Arc::new(registered),
            sandbox_selection: None,
            history: Arc::default(),
            max_steps: agent_pieces::DEFAULT_MAX_STEPS,
            default_model: None,
            live: Arc::default(),
        })
    }

    fn new_session(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            tools: self.tools.clone(),
            sandbox_selection: self.sandbox_selection.clone(),
            history: Arc::default(),
            max_steps: self.max_steps,
            default_model: self.default_model.clone(),
            live: self.live.clone(),
        }
    }

    fn with_live_settings(mut self, live: Arc<LiveSettings>) -> Self {
        self.live = live;
        self
    }

    fn default_sandbox(&self, working_directory: &Path) -> Arc<dyn SandboxProvider> {
        Arc::new(
            OsSandbox::new(working_directory.to_path_buf()).with_live_settings(self.live.clone()),
        )
    }

    fn with_max_steps(mut self, max_steps: u32) -> Self {
        self.max_steps = max_steps.max(1);
        self
    }

    fn with_default_model(mut self, model: String) -> Self {
        self.default_model = Some(model);
        self
    }

    fn with_sandbox(mut self, selection: Arc<SandboxSelection>) -> Self {
        self.sandbox_selection = Some(selection);
        self
    }

    fn capabilities() -> LoopCapabilities {
        LoopCapabilities {
            supports_steering: false,
            steering_mode: SteeringMode::TurnBoundary,
            stops_turn_in_place: false,
            tool_dispatch: agent_spi::ToolDispatch::Host,
        }
    }

    async fn execute_run(
        &self,
        mode: LoopMode,
        profile_id: AgentProfileId,
        request: RunRequest,
        environment: Arc<SessionEnvironment>,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        if !controls.trusted {
            return Err(HarnessError::Protocol(
                "Agents are paused in Restricted mode".into(),
            ));
        }
        let mut tools = self.tools.clone();
        if !environment.tools.is_empty() {
            let registered = Arc::make_mut(&mut tools);
            for implementation in &environment.tools {
                let definition = implementation.definition();
                if registered.contains_key(&definition.name) {
                    return Err(HarnessError::Protocol("duplicate native agent tool".into()));
                }
                registered.insert(
                    definition.name.clone(),
                    RegisteredTool {
                        definition,
                        implementation: implementation.clone(),
                    },
                );
            }
        }
        let (output, events) = mpsc::channel(8);
        let mut runner = TurnRunner {
            mode,
            profile_id,
            provider: self.provider.clone(),
            tools,
            sandbox_selection: environment
                .sandbox_selection
                .clone()
                .or_else(|| self.sandbox_selection.clone()),
            history: self.history.clone(),
            turn: TurnState::new(self.default_model.clone()),
            max_steps: self.max_steps,
            live: self.live.clone(),
            environment,
            controls,
            output,
        };
        let driver = async move {
            let cancellation = runner.controls.interrupt.clone();
            let result = {
                let run = runner.run(request).fuse();
                let interrupted = cancellation.cancelled().fuse();
                futures::pin_mut!(run, interrupted);
                futures::select_biased! {
                    () = interrupted => None,
                    result = run => Some(result),
                }
            };
            let refused = matches!(&result, Some(Err(error)) if error.is::<RequestRejected>());
            let (status, outcome, error) = match result {
                None => (DoneStatus::Interrupted, TurnOutcome::Stopped, None),
                Some(Ok(outcome)) => (DoneStatus::Completed, outcome, None),
                Some(Err(error)) => (
                    DoneStatus::Errored,
                    TurnOutcome::Error,
                    Some(redact_secrets(&redact_command(&error.to_string()))),
                ),
            };
            runner.turn.save_history(refused);
            let record = runner.turn.record(outcome, &runner.environment.pieces);
            if let Err(error) = runner.emit(AgentEvent::TurnRecorded { record }).await {
                log::error!(
                    "failed to report a native agent turn: {}",
                    redact_secrets(&redact_command(&error.to_string()))
                );
            }
            if let Err(error) = runner
                .emit(AgentEvent::Done {
                    status,
                    result: None,
                    error,
                    session_id: None,
                })
                .await
            {
                runner.controls.interrupt.cancel();
                return Some(Err(HarnessError::Protocol(redact_secrets(
                    &redact_command(&error.to_string()),
                ))));
            }
            None
        };
        Ok(stream::select(
            events,
            stream::once(driver).filter_map(futures::future::ready),
        )
        .boxed())
    }
}

struct TurnRunner {
    mode: LoopMode,
    profile_id: AgentProfileId,
    provider: Arc<dyn ModelProvider>,
    tools: Arc<BTreeMap<String, RegisteredTool>>,
    sandbox_selection: Option<Arc<SandboxSelection>>,
    history: Arc<tokio::sync::Mutex<History>>,
    environment: Arc<SessionEnvironment>,
    controls: RunControls,
    output: mpsc::Sender<Result<AgentEvent, HarnessError>>,
    max_steps: u32,
    live: Arc<LiveSettings>,
    turn: TurnState,
}

/// What a turn has done so far. It lives outside the turn's future, which is dropped when the
/// person stops the turn.
struct TurnState {
    started_at: SystemTime,
    model: Option<String>,
    /// Held for the whole turn. `None` when the turn leaves no history behind.
    history: Option<tokio::sync::OwnedMutexGuard<History>>,
    messages: Vec<ModelMessage>,
    /// How many of `messages` the provider took with the last request it accepted in this turn.
    accepted: Option<usize>,
    /// The reply being streamed, not yet part of `messages`.
    partial_text: String,
    request: Option<RequestUsage>,
    usage: TokenUsage,
    steps: u32,
    tools: Vec<ToolEvent>,
    check_passed: Option<bool>,
    failed_checks: u32,
}

/// The conversation a chat's next prompt continues.
#[derive(Default)]
struct History {
    messages: Vec<ModelMessage>,
    /// The provider refused the last request it judged. If it refuses the next prompt too, these
    /// messages are the likely cause.
    refused: bool,
}

/// Token counts of the request in flight.
struct RequestUsage {
    estimated_input: u64,
    estimated_output: u64,
    reported: Option<TokenUsage>,
}

impl TurnState {
    fn new(model: Option<String>) -> Self {
        Self {
            started_at: SystemTime::now(),
            model,
            history: None,
            messages: Vec::new(),
            accepted: None,
            partial_text: String::new(),
            request: None,
            usage: TokenUsage::default(),
            steps: 0,
            tools: Vec::new(),
            check_passed: None,
            failed_checks: 0,
        }
    }

    fn settle_usage(&mut self) {
        if let Some(request) = self.request.take() {
            self.usage += request.reported.unwrap_or(TokenUsage {
                input: request.estimated_input,
                cached_input: 0,
                output: request.estimated_output,
                source: UsageSource::Estimated,
            });
        }
    }

    fn save_history(&mut self, refused: bool) {
        let Some(mut history) = self.history.take() else {
            return;
        };
        history.refused = refused || (history.refused && self.accepted.is_none());
        let mut messages = std::mem::take(&mut self.messages);
        let mut unanswered = INTERRUPTED_TOOL;
        if refused {
            // A provider that refused these messages would refuse them again with the next prompt.
            // What it had accepted stays, with its reply to that.
            let Some(accepted) = self.accepted else {
                return;
            };
            messages.truncate(accepted + 1);
            unanswered = REFUSED_TOOL_RESULT;
        }
        close_open_messages(
            &mut messages,
            std::mem::take(&mut self.partial_text),
            unanswered,
        );
        history.messages = messages;
    }

    fn record(&mut self, outcome: TurnOutcome, pieces: &[Arc<dyn ResultTransform>]) -> TurnRecord {
        self.settle_usage();
        TurnRecord {
            started_at: unix_millis(self.started_at),
            ended_at: unix_millis(SystemTime::now()),
            model: self.model.clone(),
            pieces: pieces.iter().map(|piece| piece.id()).collect(),
            steps: self.steps,
            outcome,
            usage: self.usage,
            check_passed: self.check_passed,
            tools: std::mem::take(&mut self.tools),
        }
    }

    fn record_check(&mut self, command: &str, output: &str, is_error: bool) {
        if !agent_pieces::CargoCommand::find(command).is_some_and(|command| command.is_check()) {
            return;
        }
        let passed = !agent_pieces::cargo_failed(output, is_error);
        self.check_passed = Some(passed);
        self.failed_checks = if passed { 0 } else { self.failed_checks + 1 };
    }
}

fn unix_millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

const INTERRUPTED_TOOL: &str =
    "Interrupted before this tool finished. It may have made some of its changes.";
const HISTORY_LEFT_OUT: &str = "The model provider refused the earlier messages of this chat, so some or all of them are left out from now on. The model no longer knows what they said.\n\n";
const REFUSED_TOOL_RESULT: &str = "This tool ran and may have made changes, but the model provider refused the request with its result, so the result is left out.";

/// Makes a conversation that stopped anywhere one that providers accept: every tool call has a
/// result, which is `unanswered` where there was none, and the next prompt follows a reply.
fn close_open_messages(messages: &mut Vec<ModelMessage>, partial_text: String, unanswered: &str) {
    if !partial_text.is_empty() {
        messages.push(ModelMessage::Assistant {
            text: partial_text,
            tool_calls: Vec::new(),
        });
        return;
    }
    let last_call = messages.iter().rposition(
        |message| matches!(message, ModelMessage::Assistant { tool_calls, .. } if !tool_calls.is_empty()),
    );
    if let Some(index) = last_call
        && let Some(ModelMessage::Assistant { tool_calls, .. }) = messages.get(index)
    {
        let answered = messages
            .iter()
            .skip(index + 1)
            .filter_map(|message| match message {
                ModelMessage::ToolResult { call_id, .. } => Some(call_id.as_str()),
                _ => None,
            })
            .collect::<HashSet<_>>();
        let results = tool_calls
            .iter()
            .filter(|call| !answered.contains(call.id.as_str()))
            .map(|call| ModelMessage::ToolResult {
                call_id: call.id.clone(),
                content: unanswered.into(),
                is_error: true,
            })
            .collect::<Vec<_>>();
        messages.extend(results);
    }
    if matches!(messages.last(), Some(ModelMessage::User(_))) {
        messages.push(ModelMessage::Assistant {
            text: "(This turn stopped before a reply.)".into(),
            tool_calls: Vec::new(),
        });
    }
}

/// What to send instead of a refused conversation that ends with a new prompt: without the turn
/// before that prompt, then only the later half of the turns, then the prompt alone.
fn shorter_conversations(messages: &[ModelMessage]) -> Vec<Vec<ModelMessage>> {
    let turns: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| matches!(message, ModelMessage::User(_)))
        .map(|(index, _)| index)
        .collect();
    let [earlier @ .., prompt] = turns.as_slice() else {
        return Vec::new();
    };
    let Some(last) = earlier.last() else {
        return Vec::new();
    };
    let (history, prompt) = messages.split_at(*prompt);
    let without_last = history.get(..*last).unwrap_or_default();
    let later_half = earlier
        .get(earlier.len() / 2)
        .and_then(|start| history.get(*start..))
        .unwrap_or_default();
    [without_last, later_half]
        .into_iter()
        .filter(|kept| !kept.is_empty() && kept.len() < history.len())
        .chain([Default::default()])
        .map(|kept| kept.iter().chain(prompt).cloned().collect())
        .collect()
}

fn estimate_request(request: &ModelCompletionRequest) -> u64 {
    let messages: u64 = request
        .messages
        .iter()
        .map(|message| match message {
            ModelMessage::System(text) | ModelMessage::User(text) => estimate_tokens(text),
            ModelMessage::Assistant { text, tool_calls } => {
                estimate_tokens(text) + tool_calls.iter().map(estimate_call).sum::<u64>()
            }
            ModelMessage::ToolResult { content, .. } => estimate_tokens(content),
        })
        .sum();
    let tools: u64 = request
        .tools
        .iter()
        .map(|tool| {
            estimate_tokens(&tool.name)
                + estimate_tokens(&tool.description)
                + estimate_tokens(&tool.input_schema.to_string())
        })
        .sum();
    messages + tools
}

fn estimate_call(call: &ModelToolCall) -> u64 {
    estimate_tokens(&call.name) + estimate_tokens(&call.input.to_string())
}

/// Pieces quote files, which can hold secrets the tool's own output did not.
struct RedactedTransform(Arc<dyn ResultTransform>);

#[async_trait]
impl ResultTransform for RedactedTransform {
    fn id(&self) -> agent_spi::PieceId {
        self.0.id()
    }

    fn applies_to(&self, call: &ToolCall) -> bool {
        self.0.applies_to(call)
    }

    async fn transform(
        &self,
        context: &TransformContext,
        call: &ToolCall,
        result: &ToolResult,
    ) -> Result<Option<agent_spi::Addition>> {
        let addition = self.0.transform(context, call, result).await?;
        Ok(addition.map(|addition| agent_spi::Addition {
            title: redact_secrets(&redact_command(&addition.title)),
            text: redact_secrets(&redact_command(&addition.text)),
        }))
    }
}

/// Where a command that goes through the sandbox runs.
struct CommandConfinement {
    provider: Arc<dyn SandboxProvider>,
    contained: bool,
}

impl CommandConfinement {
    /// Fixes the provider before anyone is asked, so that a sandbox picked in the meantime cannot
    /// change what was allowed.
    async fn for_call(
        tool: &dyn AgentTool,
        input: &serde_json::Value,
        context: &ToolExecutionContext,
    ) -> Option<Self> {
        if !tool.runs_commands_in_sandbox() {
            return None;
        }
        let provider = context.sandbox_selection.as_ref()?.current();
        let contained = !tool.requests_unconfined(input) && {
            let provider = provider.clone();
            smol::unblock(move || provider.capabilities().contains_commands()).await
        };
        Some(Self {
            provider,
            contained,
        })
    }

    fn context(&self, context: &ToolExecutionContext) -> ToolExecutionContext {
        let provider = if self.contained {
            None
        } else {
            self.provider.unconfined()
        };
        ToolExecutionContext {
            working_directory: context.working_directory.clone(),
            cancellation: context.cancellation.clone(),
            sandbox_selection: Some(Arc::new(SandboxSelection::new(
                provider.unwrap_or_else(|| self.provider.clone()),
            ))),
        }
    }
}

impl TurnRunner {
    async fn emit(&mut self, mut event: AgentEvent) -> Result<()> {
        for middleware in &self.environment.middlewares {
            middleware
                .on_post_event(&self.profile_id, &mut event)
                .await?;
        }
        NativeGuardrails
            .on_post_event(&self.profile_id, &mut event)
            .await?;
        self.output.send(Ok(event)).await?;
        Ok(())
    }

    async fn run(&mut self, request: RunRequest) -> Result<TurnOutcome> {
        let mut turn = TurnEnvelope {
            profile_id: self.profile_id.clone(),
            request,
        };
        for middleware in &self.environment.middlewares {
            check_decision(middleware.on_pre_turn(&mut turn).await?)?;
        }
        let request = turn.request;
        if !request.attachments.is_empty()
            || !request.skills.is_empty()
            || request.fork.is_some()
            || request.resume.is_some()
            || request.drop_prompt.is_some()
        {
            bail!("this native agent cannot use attachments, skills, or saved agent sessions");
        }
        let context = ToolExecutionContext {
            working_directory: request.cwd.into(),
            cancellation: self.controls.interrupt.clone(),
            sandbox_selection: self.sandbox_selection.clone(),
        };
        let history = self.history.clone().lock_owned().await;
        if !request.ephemeral {
            self.turn.messages = history.messages.clone();
            self.turn.history = Some(history);
        }
        self.turn.messages.push(ModelMessage::User(request.prompt));
        let mut model = request.model;
        for step_index in 0..self.max_steps as usize {
            let mut step = StepContext {
                profile_id: self.profile_id.clone(),
                step_index,
                model: model.clone(),
                permission: *self.controls.permission.borrow(),
            };
            for middleware in &self.environment.middlewares {
                check_decision(middleware.on_pre_step(&mut step).await?)?;
            }
            model = step.model;
            if model.is_some() {
                self.turn.model = model.clone();
            }
            let completion = ModelCompletionRequest {
                settings: TurnSettings {
                    model: model.clone(),
                    reasoning: request.reasoning,
                    model_options: request.model_options.clone(),
                },
                messages: self.turn.messages.clone(),
                tools: match self.mode {
                    LoopMode::React => self
                        .tools
                        .values()
                        .map(|tool| tool.definition.clone())
                        .collect(),
                    LoopMode::Programmatic => {
                        vec![programmatic::program_tool_definition(&self.tools)]
                    }
                },
            };
            self.turn.steps += 1;
            let (mut stream, estimated_input) =
                self.request_completion(completion, &context).await?;
            self.turn.accepted = Some(self.turn.messages.len());
            // Counted only once the provider accepted the request.
            self.turn.request = Some(RequestUsage {
                estimated_input,
                estimated_output: 0,
                reported: None,
            });
            let mut calls: Vec<ModelToolCall> = Vec::new();
            let finish = loop {
                match stream
                    .next()
                    .await
                    .transpose()?
                    .ok_or_else(|| anyhow!("model stream ended before completion"))?
                {
                    ModelStreamChunk::TextDelta(delta) => {
                        self.turn.partial_text.push_str(&delta);
                        self.count_output(estimate_tokens(&delta));
                        self.emit(AgentEvent::TextDelta { text: delta }).await?;
                    }
                    ModelStreamChunk::ReasoningDelta(text) => {
                        self.count_output(estimate_tokens(&text));
                        self.emit(AgentEvent::ReasoningDelta { text }).await?
                    }
                    ModelStreamChunk::ToolCall(call) => {
                        if calls.len() == MAX_TOOLS_PER_STEP
                            || call.id.is_empty()
                            || calls.iter().any(|previous| previous.id == call.id)
                        {
                            bail!("model returned an invalid tool call batch");
                        }
                        self.count_output(estimate_call(&call));
                        calls.push(call);
                    }
                    ModelStreamChunk::Usage(usage) => self.report_usage(usage),
                    ModelStreamChunk::Finished(reason) => break reason,
                }
            };
            self.read_late_usage(stream).await;
            self.turn.settle_usage();
            match finish {
                ModelFinishReason::Stop if calls.is_empty() => {
                    let text = std::mem::take(&mut self.turn.partial_text);
                    self.turn.messages.push(ModelMessage::Assistant {
                        text,
                        tool_calls: Vec::new(),
                    });
                    return Ok(TurnOutcome::Completed);
                }
                ModelFinishReason::ToolCalls if !calls.is_empty() => {}
                _ => bail!("model did not complete a valid turn"),
            }
            let text = std::mem::take(&mut self.turn.partial_text);
            self.turn.messages.push(ModelMessage::Assistant {
                text,
                tool_calls: calls.clone(),
            });
            for call in calls {
                let result = match self.mode {
                    LoopMode::React => {
                        let pieces = self.environment.pieces.clone();
                        self.execute_tool(&context, &call, &pieces).await?
                    }
                    LoopMode::Programmatic => self.execute_program(&context, &call).await?,
                };
                self.turn.messages.push(ModelMessage::ToolResult {
                    call_id: call.id,
                    content: result.model_view(),
                    is_error: result.is_error(),
                });
                let failed_checks = self.turn.failed_checks;
                if failed_checks >= self.live.max_failed_checks() {
                    let failures = if failed_checks == 1 {
                        "a check failed".to_string()
                    } else {
                        format!("{failed_checks} checks in a row failed")
                    };
                    let text = format!(
                        "Moon stopped this turn because {failures}. The file changes and the chat history are kept."
                    );
                    self.emit(AgentEvent::TextDelta { text: text.clone() })
                        .await?;
                    close_open_messages(&mut self.turn.messages, String::new(), INTERRUPTED_TOOL);
                    self.turn.messages.push(ModelMessage::Assistant {
                        text,
                        tool_calls: Vec::new(),
                    });
                    return Ok(TurnOutcome::Stopped);
                }
            }
        }
        self.emit(AgentEvent::StepBudgetReached {
            steps: self.max_steps,
        })
        .await?;
        Ok(TurnOutcome::Budget)
    }

    /// Asks for the next reply. When the provider refuses a prompt right after it refused another
    /// one, the chat could never go on, so earlier messages are left out until it accepts.
    async fn request_completion(
        &mut self,
        completion: ModelCompletionRequest,
        context: &ToolExecutionContext,
    ) -> Result<(BoxStream<'static, Result<ModelStreamChunk>>, u64)> {
        let refused_before = self
            .turn
            .history
            .as_ref()
            .is_some_and(|history| history.refused);
        let retries = if refused_before && self.turn.accepted.is_none() {
            shorter_conversations(&completion.messages)
        } else {
            Vec::new()
        };
        let ModelCompletionRequest {
            settings,
            messages,
            tools,
        } = completion;
        let mut refusal = None;
        for messages in iter::once(messages).chain(retries) {
            let request = ModelCompletionRequest {
                settings: settings.clone(),
                messages: messages.clone(),
                tools: tools.clone(),
            };
            let input = estimate_request(&request);
            match self
                .provider
                .stream_completion(request, context.cancellation.clone())
                .await
            {
                Ok(stream) => {
                    if refusal.is_some() {
                        self.turn.messages = messages;
                        self.emit(AgentEvent::TextDelta {
                            text: HISTORY_LEFT_OUT.into(),
                        })
                        .await?;
                    }
                    return Ok((stream, input));
                }
                Err(error) if error.is::<RequestRejected>() => refusal = refusal.or(Some(error)),
                Err(error) => return Err(error),
            }
        }
        Err(refusal.unwrap_or_else(|| anyhow!("the model provider was not asked")))
    }

    fn count_output(&mut self, tokens: u64) {
        if let Some(request) = &mut self.turn.request {
            request.estimated_output += tokens;
        }
    }

    /// Later reports replace earlier ones, because providers report running totals.
    fn report_usage(&mut self, usage: TokenUsage) {
        if let Some(request) = &mut self.turn.request {
            request.reported = Some(usage);
        }
    }

    /// The reply is complete at this point, so a stream that breaks or stalls costs only its usage.
    async fn read_late_usage(&mut self, mut stream: BoxStream<'static, Result<ModelStreamChunk>>) {
        // This runs outside GPUI, so there is no executor to ask for a timer.
        #[allow(clippy::disallowed_methods)]
        let mut timeout = futures::FutureExt::fuse(smol::Timer::after(USAGE_GRACE));
        loop {
            let chunk = futures::select_biased! {
                chunk = stream.next().fuse() => chunk,
                _ = timeout => return,
            };
            match chunk {
                Some(Ok(ModelStreamChunk::Usage(usage))) => self.report_usage(usage),
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    log::debug!("the model stream broke after its reply: {error:#}");
                    return;
                }
                None => return,
            }
        }
    }

    async fn execute_tool(
        &mut self,
        context: &ToolExecutionContext,
        call: &ModelToolCall,
        pieces: &[Arc<dyn ResultTransform>],
    ) -> Result<ToolResult> {
        let Some(tool) = self
            .tools
            .get(&call.name)
            .map(|tool| tool.implementation.clone())
        else {
            return Ok(ToolResult::new("Unknown tool".into(), true));
        };
        let mut pending = PendingToolCall {
            profile_id: self.profile_id.clone(),
            tool_id: call.id.clone(),
            call: tool.describe(&call.input),
            permission: *self.controls.permission.borrow(),
        };
        for middleware in &self.environment.middlewares {
            check_decision(middleware.on_pre_tool_call(&mut pending).await?)?;
        }
        let requirement = tool.required_permission();
        let guardrail_allows = !denies_without_asking(pending.permission, requirement)
            && matches!(
                NativeGuardrails.on_pre_tool_call(&mut pending).await?,
                MiddlewareDecision::Continue
            );
        let described = pending.call.clone();
        self.emit(AgentEvent::ToolCall {
            id: call.id.clone(),
            call: pending.call,
        })
        .await?;
        let confinement = if guardrail_allows {
            CommandConfinement::for_call(tool.as_ref(), &call.input, context).await
        } else {
            None
        };
        let contained = confinement
            .as_ref()
            .map(|confinement| confinement.contained);
        let allowed = guardrail_allows
            && self
                .approve(
                    call,
                    &described,
                    requirement,
                    contained,
                    &context.working_directory,
                )
                .await;
        let started_at = Instant::now();
        let result = if allowed {
            match &confinement {
                Some(confinement) => {
                    tool.execute(call.input.clone(), &confinement.context(context))
                        .await
                }
                None => tool.execute(call.input.clone(), context).await,
            }
        } else {
            Err(anyhow!("Tool permission denied"))
        };
        let duration = started_at.elapsed();
        let (content, is_error) = match result {
            Ok(output) => (output, false),
            Err(error) => (error.to_string(), true),
        };
        let content = redact_secrets(&redact_command(&content));
        let sandboxed = match &described {
            ToolCall::Exec { command } if allowed => {
                self.turn.record_check(command, &content, is_error);
                Some(contained.unwrap_or(false))
            }
            _ => None,
        };
        let diff = (!is_error)
            .then(|| described.clone())
            .and_then(|described| match described {
                ToolCall::EditFile {
                    path,
                    old_string,
                    new_string: Some(new_text),
                } if !path.is_empty() => Some(ToolDiff {
                    path,
                    old_text: old_string,
                    new_text,
                }),
                ToolCall::WriteFile {
                    path,
                    content: Some(new_text),
                } if !path.is_empty() => Some(ToolDiff {
                    path,
                    old_text: None,
                    new_text,
                }),
                _ => None,
            });
        self.emit(AgentEvent::ToolResult {
            id: call.id.clone(),
            is_error,
            output: Some(content.clone()),
            diff,
        })
        .await?;
        let result = ToolResult::new(content, is_error);
        let (result, runs) = if allowed && !pieces.is_empty() {
            let pieces = pieces
                .iter()
                .map(|piece| Arc::new(RedactedTransform(piece.clone())) as Arc<dyn ResultTransform>)
                .collect::<Vec<_>>();
            let transform_context = TransformContext {
                working_directory: context.working_directory.clone(),
                cancellation: context.cancellation.clone(),
                deadline: PIECE_DEADLINE,
                max_tokens: agent_pieces::MAX_PACKET_TOKENS,
            };
            apply_transforms(&pieces, &transform_context, &described, result).await
        } else {
            (result, Vec::new())
        };
        self.record_tool(&call.name, &result, duration, sandboxed, runs);
        if !result.annotations().is_empty() {
            self.emit(AgentEvent::ToolAnnotated {
                id: call.id.clone(),
                annotations: result.annotations().to_vec(),
            })
            .await?;
        }
        Ok(result)
    }

    fn record_tool(
        &mut self,
        tool: &str,
        result: &ToolResult,
        duration: Duration,
        sandboxed: Option<bool>,
        pieces: Vec<PieceRun>,
    ) {
        self.turn.tools.push(ToolEvent {
            step: self.turn.steps,
            tool: tool.to_string(),
            raw_bytes: result.raw().len() as u64,
            duration_ms: duration.as_millis() as u64,
            sandboxed,
            is_error: result.is_error(),
            pieces,
        });
    }

    async fn approve(
        &self,
        call: &ModelToolCall,
        described: &ToolCall,
        requirement: ToolPermissionRequirement,
        contained: Option<bool>,
        cwd: &Path,
    ) -> bool {
        let permission = *self.controls.permission.borrow();
        match (permission, requirement) {
            (_, ToolPermissionRequirement::Read) | (PermissionMode::FullAccess, _) => true,
            (PermissionMode::ReadOnly | PermissionMode::DontAsk, _) => false,
            _ => {
                let mut kind = permission_kind(call, described, requirement);
                // Saved rules allow a command by its words, which says nothing about running it
                // unconfined. Naming the shell that runs it keeps those rules from matching.
                if contained == Some(false)
                    && let PermissionKind::Exec { command, argv } = &mut kind
                {
                    *argv = Some(vec!["sh".into(), "-c".into(), command.clone()]);
                }
                let request = PermissionRequest::new(
                    call.id.clone(),
                    self.controls.session_id.as_ref(),
                    self.profile_id.clone(),
                    kind,
                    cwd.to_path_buf(),
                )
                .with_tool_use_id(call.id.clone())
                .contained(contained == Some(true));
                let mode = *self.controls.mode.borrow();
                let cancel = self.controls.interrupt.clone();
                let decision = if cancel.is_cancelled() {
                    agent_spi::PermissionDecision::Cancelled
                } else if let Some(gate) = &self.controls.permission_gate {
                    gate.decide(request, mode, cancel).await
                } else {
                    decision_without_gate(&request.kind)
                };
                decision.allows()
                    && !matches!(
                        *self.controls.permission.borrow(),
                        PermissionMode::ReadOnly | PermissionMode::DontAsk
                    )
            }
        }
    }
}

fn permission_kind(
    call: &ModelToolCall,
    described: &ToolCall,
    requirement: ToolPermissionRequirement,
) -> PermissionKind {
    match described {
        ToolCall::EditFile { path, .. } | ToolCall::WriteFile { path, .. } if !path.is_empty() => {
            PermissionKind::Edit {
                paths: vec![PathBuf::from(path)],
            }
        }
        ToolCall::ApplyPatch { path: Some(path) } if !path.is_empty() => PermissionKind::Edit {
            paths: vec![PathBuf::from(path)],
        },
        ToolCall::Exec { command } if !command.is_empty() => PermissionKind::Exec {
            command: command.clone(),
            argv: None,
        },
        ToolCall::WebFetch { url, .. } => PermissionKind::Network {
            host: extract_host(url),
        },
        ToolCall::Mcp { server, tool, .. } => PermissionKind::Mcp {
            server: server.clone(),
            tool: tool.clone(),
        },
        _ => match requirement {
            ToolPermissionRequirement::Edit => {
                let paths: Vec<PathBuf> = ["path", "file_path", "filepath"]
                    .iter()
                    .filter_map(|key| call.input.get(*key).and_then(serde_json::Value::as_str))
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from)
                    .collect();
                if paths.is_empty() {
                    PermissionKind::Other {
                        title: call.name.clone(),
                        detail: call.input.to_string(),
                    }
                } else {
                    PermissionKind::Edit { paths }
                }
            }
            ToolPermissionRequirement::Execute => {
                if let Some(command) = call
                    .input
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .filter(|command| !command.is_empty())
                {
                    PermissionKind::Exec {
                        command: command.to_owned(),
                        argv: None,
                    }
                } else {
                    PermissionKind::Other {
                        title: call.name.clone(),
                        detail: call.input.to_string(),
                    }
                }
            }
            ToolPermissionRequirement::Read => PermissionKind::Other {
                title: call.name.clone(),
                detail: String::new(),
            },
        },
    }
}

fn extract_host(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(trimmed);
    let without_user = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if let Some(bracketed) = without_user.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or(without_user)
    } else {
        without_user.split(':').next().unwrap_or(without_user)
    };
    if host.is_empty() {
        trimmed.to_owned()
    } else {
        host.to_owned()
    }
}

/// `DontAsk` never prompts and the native agent has no allowlist, so like `ReadOnly` it
/// denies every tool that needs more than read access. The tool's declared requirement is
/// checked because many tools, such as git staging, describe themselves as `ToolCall::Unknown`.
fn denies_without_asking(
    permission: PermissionMode,
    requirement: ToolPermissionRequirement,
) -> bool {
    matches!(
        permission,
        PermissionMode::ReadOnly | PermissionMode::DontAsk
    ) && requirement != ToolPermissionRequirement::Read
}

struct NativeGuardrails;

#[async_trait]
impl AgentMiddleware for NativeGuardrails {
    async fn on_pre_tool_call(
        &self,
        pending: &mut PendingToolCall,
    ) -> Result<MiddlewareDecision, HarnessError> {
        use agent_spi::ToolCall;
        if matches!(
            pending.permission,
            PermissionMode::ReadOnly | PermissionMode::DontAsk
        ) && matches!(
            &pending.call,
            ToolCall::WriteFile { .. }
                | ToolCall::EditFile { .. }
                | ToolCall::ApplyPatch { .. }
                | ToolCall::Exec { .. }
        ) {
            return Ok(MiddlewareDecision::Abort {
                reason: "Tool permission denied".into(),
            });
        }
        Ok(MiddlewareDecision::Continue)
    }

    async fn on_post_event(
        &self,
        _: &AgentProfileId,
        event: &mut AgentEvent,
    ) -> Result<(), HarnessError> {
        let detail = match event {
            AgentEvent::Error { message } => Some(message),
            AgentEvent::ToolResult { output, .. } => output.as_mut(),
            AgentEvent::Done { error, .. } => error.as_mut(),
            _ => None,
        };
        if let Some(detail) = detail {
            *detail = redact_secrets(&redact_command(detail));
        }
        Ok(())
    }
}

fn check_decision(decision: MiddlewareDecision) -> Result<()> {
    match decision {
        MiddlewareDecision::Continue => Ok(()),
        MiddlewareDecision::Abort { reason } => bail!("{reason}"),
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod turn_tests;
