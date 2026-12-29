use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use agent_pieces::{
    CargoCommand, ENCLOSING_SYMBOLS, FAILURE_PACKET, READ_SYMBOL, TurnPieces, cargo_failed,
};
use agent_sandbox::protected_paths::{ProtectedPath, classify_path};
use agent_spi::{
    AgentEvent, AgentLoop as _, AgentMode, AgentProfileId, AgentTool, CancellationToken,
    ModelProvider, PermissionDecision, PermissionGate, PermissionKind, PermissionMode,
    PermissionRequest, PieceId, RunControls, RunRequest, SandboxSelection, SessionEnvironment,
    ToolCall, TurnOutcome, TurnRecord,
};
use anyhow::{Context as _, Result, anyhow, ensure};
use async_trait::async_trait;
use client::{Client, UserStore};
use futures::StreamExt as _;
use gpui::{App, AppContext as _, AsyncApp, Entity, UpdateGlobal as _};
use http_client::HttpClientWithUrl;
use language::LanguageRegistry;
use node_runtime::NodeRuntime;
use plugin_agent_native_dsh::{NativeReactLoop, OsSandbox, ReadSandboxFile};
use plugin_ide_agent_tools::IdeToolSession;
use project::{LocalProjectFlags, Project, RealFs};
use serde::{Deserialize, Serialize};
use settings::SettingsStore;

use crate::{
    Checkout, Confinement, RecordedReply, RecordingProvider, ReplayProvider, Task, Validation,
    ended_by_provider_failure,
};

const RECORD_VERSION: u32 = 1;
const BASE_OUTPUT_BYTES: usize = 600;

/// The arms of the pilot. `A0` is the agent with every piece off.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    clap::ValueEnum,
)]
pub enum Branch {
    #[value(name = "A0")]
    A0,
    #[value(name = "A1")]
    A1,
    #[value(name = "A2")]
    A2,
    #[value(name = "A3")]
    A3,
    #[value(name = "A4")]
    A4,
}

impl Branch {
    pub const ALL: [Self; 5] = [Self::A0, Self::A1, Self::A2, Self::A3, Self::A4];

    pub fn pieces(self) -> &'static [&'static str] {
        match self {
            Self::A0 => &[],
            Self::A1 => &[ENCLOSING_SYMBOLS],
            Self::A2 => &[ENCLOSING_SYMBOLS, READ_SYMBOL],
            Self::A3 => &[FAILURE_PACKET],
            Self::A4 => &[ENCLOSING_SYMBOLS, READ_SYMBOL, FAILURE_PACKET],
        }
    }

    fn settings(self) -> String {
        let pieces = self
            .pieces()
            .iter()
            .map(|piece| (piece.to_string(), serde_json::Value::Bool(true)))
            .collect::<serde_json::Map<_, _>>();
        serde_json::json!({
            // A server may have to be downloaded, and one that is still indexing would answer
            // differently from run to run.
            "enable_language_server": false,
            "native_agent": {"harness": {"pieces": {"*": pieces}}},
        })
        .to_string()
    }
}

impl std::fmt::Display for Branch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSource {
    Live,
    /// The model's answers came from a file, so the run is no evidence for a decision.
    Replay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckStep {
    pub step: u32,
    pub passed: bool,
}

/// One line of the results file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub version: u32,
    pub task: String,
    pub task_digest: String,
    pub branch: Branch,
    /// Counts from 0. The provider takes no seed, so repeats differ only by the model's sampling.
    pub repeat: u32,
    pub source: RunSource,
    pub model: String,
    pub max_steps: u32,
    /// Whether the task's own check passed after the agent finished.
    pub success: bool,
    pub check_exit_code: Option<i32>,
    pub check_ms: u64,
    pub check_sandboxed: bool,
    pub error: Option<String>,
    /// The provider or the connection failed, so the run says nothing about the branch and has to
    /// be repeated.
    pub provider_failed: bool,
    /// The cargo checks the agent ran itself.
    pub agent_checks: Vec<CheckStep>,
    /// What the agent asked for that only a person could allow.
    pub denied_requests: u32,
    pub turn: TurnRecord,
}

impl RunRecord {
    /// Steps from the agent's first failed check to the next one that passed. `None` when no
    /// check failed or none passed afterwards.
    pub fn steps_to_pass(&self) -> Option<u32> {
        let failed_at = self.agent_checks.iter().position(|check| !check.passed)?;
        let rest = self.agent_checks.get(failed_at..)?;
        let passed = rest.iter().find(|check| check.passed)?;
        Some(passed.step.saturating_sub(rest.first()?.step))
    }

    pub fn key(&self) -> PlannedRun {
        PlannedRun {
            task: self.task.clone(),
            branch: self.branch,
            repeat: self.repeat,
        }
    }
}

pub fn read_records(path: &Path) -> Result<Vec<RunRecord>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading the results {}", path.display()))?;
    let records: Vec<RunRecord> =
        crate::parse_json_lines(&text).with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        records
            .iter()
            .all(|record| record.version == RECORD_VERSION),
        "{} was written by another version of agent_eval",
        path.display()
    );
    Ok(records)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PlannedRun {
    pub task: String,
    pub branch: Branch,
    pub repeat: u32,
}

/// Runs the branches of a task right after each other, so that a change at the provider affects
/// all of them. The branch that goes first changes, because it meets the emptiest caches.
pub fn plan(tasks: &[&Task], branches: &[Branch], repeats: u32) -> Vec<PlannedRun> {
    let branches = branches.iter().copied().collect::<BTreeSet<_>>();
    let mut runs = Vec::new();
    for repeat in 0..repeats {
        for (index, task) in tasks.iter().enumerate() {
            let first = (index + repeat as usize) % branches.len().max(1);
            for branch in branches.iter().cycle().skip(first).take(branches.len()) {
                runs.push(PlannedRun {
                    task: task.id.clone(),
                    branch: *branch,
                    repeat,
                });
            }
        }
    }
    runs
}

pub enum ModelSource {
    Live(Arc<dyn ModelProvider>),
    Replay(Vec<RecordedReply>),
}

pub struct RunOptions {
    pub model: String,
    pub max_steps: u32,
    pub agent_timeout: Duration,
    pub warm_timeout: Duration,
    pub check_timeout: Duration,
    pub confinement: Confinement,
}

/// What opening a project needs, shared by all runs.
pub struct EvalApp {
    client: Arc<Client>,
    user_store: Entity<UserStore>,
    languages: Arc<LanguageRegistry>,
    filesystem: Arc<RealFs>,
}

impl EvalApp {
    /// Needs the settings to be loaded.
    pub fn new(languages: Arc<LanguageRegistry>, cx: &mut App) -> Result<Self> {
        agent_pieces::init(cx)?;
        let client = Client::new(Arc::new(HttpClientWithUrl::new(
            cx.http_client(),
            "http://localhost",
            None,
        )));
        Ok(Self {
            user_store: cx.new(|cx| UserStore::new(client.clone(), cx)),
            client,
            languages,
            filesystem: Arc::new(RealFs::new(None, cx.background_executor().clone())),
        })
    }

    async fn open(&self, root: &Path, cx: &mut AsyncApp) -> Result<Entity<Project>> {
        let project = cx.update(|cx| {
            Project::local(
                self.client.clone(),
                NodeRuntime::unavailable(),
                self.user_store.clone(),
                self.languages.clone(),
                self.filesystem.clone(),
                None,
                LocalProjectFlags {
                    init_worktree_trust: false,
                    ..Default::default()
                },
                cx,
            )
        });
        let (worktree, _) = project
            .update(cx, |project, cx| {
                project.find_or_create_worktree(root, true, cx)
            })
            .await?;
        let scan = worktree
            .read_with(cx, |worktree, _| {
                worktree.as_local().map(|local| local.scan_complete())
            })
            .context("the checkout did not open as a local folder")?;
        scan.await;
        Ok(project)
    }
}

/// Stands in for the person in a run nobody watches: allows edits inside the checkout and
/// commands the sandbox contains, and refuses the rest.
struct UnattendedGate {
    root: PathBuf,
    denied: AtomicU32,
}

#[async_trait]
impl PermissionGate for UnattendedGate {
    async fn decide(
        &self,
        request: PermissionRequest,
        _: AgentMode,
        cancel: CancellationToken,
    ) -> PermissionDecision {
        if cancel.is_cancelled() {
            return PermissionDecision::Cancelled;
        }
        let allowed = match &request.kind {
            PermissionKind::Edit { paths } => paths.iter().all(|path| {
                classify_path(&self.root, &self.root.join(path)) != Some(ProtectedPath::Git)
            }),
            PermissionKind::Exec { .. } => request.contained,
            _ => false,
        };
        if allowed {
            return PermissionDecision::AllowOnce;
        }
        self.denied.fetch_add(1, Ordering::Relaxed);
        PermissionDecision::Deny {
            reason: Some("Nobody is here to allow this during an evaluation.".into()),
        }
    }
}

/// Runs one task from its base commit and checks the result.
pub async fn run_task(
    task: &Task,
    planned: &PlannedRun,
    checkout: &Checkout,
    source: ModelSource,
    options: &RunOptions,
    app: &EvalApp,
    cx: &mut AsyncApp,
) -> Result<(RunRecord, Vec<RecordedReply>)> {
    checkout.reset(&task.base_commit).await?;
    checkout
        .warm(task, options.confinement, options.warm_timeout)
        .await?;
    let (run_source, provider, replay) = match source {
        ModelSource::Live(provider) => (RunSource::Live, provider, None),
        ModelSource::Replay(replies) => {
            let replay = Arc::new(ReplayProvider::new(replies));
            (
                RunSource::Replay,
                replay.clone() as Arc<dyn ModelProvider>,
                Some(replay),
            )
        }
    };
    let recorder = Arc::new(RecordingProvider::new(provider));
    let gate = Arc::new(UnattendedGate {
        root: checkout.root().to_path_buf(),
        denied: AtomicU32::new(0),
    });
    let finished = run_agent(
        task,
        planned.branch,
        checkout,
        recorder.clone(),
        gate.clone(),
        options,
        app,
        cx,
    )
    .await?;
    if let Some(replay) = replay {
        replay
            .finish()
            .context("the replay did not follow the recording")?;
    }
    let replies = recorder.replies();
    let provider_failed =
        finished.turn.outcome == TurnOutcome::Error && ended_by_provider_failure(&replies);
    let started_at = Instant::now();
    let check = if provider_failed {
        None
    } else {
        Some(
            checkout
                .check(task, options.confinement, options.check_timeout)
                .await?,
        )
    };
    let record = RunRecord {
        version: RECORD_VERSION,
        task: task.id.clone(),
        task_digest: task.digest(),
        branch: planned.branch,
        repeat: planned.repeat,
        source: run_source,
        model: options.model.clone(),
        max_steps: options.max_steps,
        success: check.as_ref().is_some_and(|check| check.passed),
        check_exit_code: check.as_ref().and_then(|check| check.exit_code),
        check_ms: started_at.elapsed().as_millis() as u64,
        check_sandboxed: options.confinement == Confinement::Sandbox,
        error: finished.error,
        provider_failed,
        agent_checks: finished.agent_checks,
        denied_requests: gate.denied.load(Ordering::Relaxed),
        turn: finished.turn,
    };
    Ok((record, replies))
}

struct FinishedTurn {
    turn: TurnRecord,
    error: Option<String>,
    agent_checks: Vec<CheckStep>,
}

async fn run_agent(
    task: &Task,
    branch: Branch,
    checkout: &Checkout,
    provider: Arc<dyn ModelProvider>,
    gate: Arc<UnattendedGate>,
    options: &RunOptions,
    app: &EvalApp,
    cx: &mut AsyncApp,
) -> Result<FinishedTurn> {
    let root = checkout.root();
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.set_user_settings(&branch.settings(), cx).result()
        })
    })
    .context("the settings of the branch are not valid")?;
    let project = app.open(root, cx).await?;
    // Both sessions answer the tools' requests, so they must outlive the turn.
    let tools = cx.update(|cx| IdeToolSession::new(&project, cx));
    let pieces = cx
        .update(|cx| TurnPieces::for_turn(&project, root, Some(&options.model), cx))
        .await;
    let enabled = pieces
        .pieces
        .iter()
        .map(|piece| piece.id())
        .collect::<BTreeSet<_>>();
    let expected = branch
        .pieces()
        .iter()
        .map(|piece| PieceId::from(*piece))
        .collect::<BTreeSet<_>>();
    ensure!(
        enabled == expected,
        "branch {branch} needs the pieces {expected:?}, but {enabled:?} are on"
    );
    let environment = SessionEnvironment {
        middlewares: Vec::new(),
        tools: tools.tools().iter().chain(&pieces.tools).cloned().collect(),
        sandbox_selection: Some(Arc::new(SandboxSelection::new(Arc::new(OsSandbox::new(
            root.to_path_buf(),
        ))))),
        pieces: pieces.pieces.clone(),
    };
    let agent = NativeReactLoop::new(provider, [Arc::new(ReadSandboxFile) as Arc<dyn AgentTool>])?
        .with_max_steps(options.max_steps)
        .with_default_model(options.model.clone());

    let interrupt = CancellationToken::new();
    let _timeout = cx.background_executor().spawn({
        let interrupt = interrupt.clone();
        let expired = cx.background_executor().timer(options.agent_timeout);
        async move {
            expired.await;
            interrupt.cancel();
        }
    });
    let (_steering, steering) = tokio::sync::mpsc::channel(1);
    let (_permissions, permission) = tokio::sync::watch::channel(PermissionMode::AcceptEdits);
    let mut events = agent
        .execute_run(
            AgentProfileId::new_static("agent-eval"),
            RunRequest {
                prompt: task.prompt.clone(),
                model: Some(options.model.clone()),
                reasoning: None,
                model_options: Default::default(),
                cwd: root
                    .to_str()
                    .context("the workspace's path must be UTF-8")?
                    .to_string(),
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
                // Dropping the sender answers a question with nothing.
                request_input: Box::new(|_| tokio::sync::oneshot::channel().1),
                steering,
                interrupt,
                permission,
                mode: agent_spi::fixed_agent_mode(AgentMode::Agent),
                permission_gate: Some(gate),
                session_id: "agent-eval".into(),
                trusted: true,
            },
        )
        .await?;

    let mut commands = HashMap::new();
    let mut results = Vec::new();
    let mut turn = None;
    let mut run_error = None;
    while let Some(event) = events.next().await {
        match event? {
            AgentEvent::ToolCall {
                id,
                call: ToolCall::Exec { command },
            } => {
                commands.insert(id, command);
            }
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                ..
            } => results.push(
                commands
                    .remove(&id)
                    .and_then(|command| CargoCommand::find(&command))
                    .filter(|command| command.is_check())
                    .map(|_| !cargo_failed(output.as_deref().unwrap_or_default(), is_error)),
            ),
            AgentEvent::TurnRecorded { record } => turn = Some(record),
            AgentEvent::Done { error, .. } => run_error = error,
            _ => {}
        }
    }
    let turn = turn.ok_or_else(|| anyhow!("the agent ended without a record of its turn"))?;
    // The loop reports one result for each tool it records, in the same order.
    let agent_checks = results
        .into_iter()
        .zip(&turn.tools)
        .filter(|(_, tool)| tool.sandboxed.is_some())
        .filter_map(|(passed, tool)| {
            Some(CheckStep {
                step: tool.step,
                passed: passed?,
            })
        })
        .collect();
    Ok(FinishedTurn {
        turn,
        error: run_error,
        agent_checks,
    })
}

/// Runs a task's check at the base and at the fix.
pub async fn validate_task(
    task: &Task,
    checkout: &Checkout,
    options: &RunOptions,
) -> Result<Validation> {
    let mut outcomes = Vec::new();
    for commit in [&task.base_commit, &task.fix_commit] {
        checkout.reset(commit).await?;
        // Fails when the commit does not build at all, which would look like a failing check.
        checkout
            .warm(task, options.confinement, options.warm_timeout)
            .await?;
        outcomes.push(
            checkout
                .check(task, options.confinement, options.check_timeout)
                .await?,
        );
    }
    let [base, fix] = outcomes.as_slice() else {
        return Err(anyhow!("a task is checked at two commits"));
    };
    if !fix.passed {
        log::warn!("{}: the fix fails its check:\n{}", task.id, fix.output_tail);
    }
    let mut start = base.output_tail.len().saturating_sub(BASE_OUTPUT_BYTES);
    while !base.output_tail.is_char_boundary(start) {
        start += 1;
    }
    Ok(Validation {
        check_digest: task.check_digest(),
        base_passed: base.passed,
        fix_passed: fix.passed,
        sandboxed: options.confinement == Confinement::Sandbox,
        platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        checked_at: chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        base_output: base
            .output_tail
            .get(start..)
            .unwrap_or_default()
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_branch_goes_first_and_repeats_stay_apart() {
        let task = |id: &str| Task {
            id: id.into(),
            base_commit: String::new(),
            fix_commit: String::new(),
            prompt: String::new(),
            check: String::new(),
            warm: None,
            check_files: Vec::new(),
        };
        let tasks = [task("a"), task("b"), task("c")];
        let tasks = tasks.iter().collect::<Vec<_>>();
        let runs = plan(&tasks, &[Branch::A3, Branch::A0, Branch::A0], 2);
        assert_eq!(runs.len(), 12, "a branch named twice runs once");
        assert_eq!(runs.iter().collect::<BTreeSet<_>>().len(), 12);
        let order = runs
            .iter()
            .map(|run| format!("{}{}{}", run.task, run.branch, run.repeat))
            .collect::<Vec<_>>();
        assert_eq!(order[..6], ["aA00", "aA30", "bA30", "bA00", "cA00", "cA30"]);
        assert_eq!(order[6], "aA31");
        assert!(plan(&tasks, &[], 2).is_empty());
    }

    #[test]
    fn an_unattended_run_allows_only_what_stays_in_the_checkout() {
        let gate = UnattendedGate {
            root: "/checkout".into(),
            denied: AtomicU32::new(0),
        };
        let decide = |kind: PermissionKind, contained: bool| {
            let request = PermissionRequest::new(
                "id",
                "session",
                AgentProfileId::new_static("test"),
                kind,
                "/checkout".into(),
            )
            .contained(contained);
            futures::executor::block_on(gate.decide(
                request,
                AgentMode::Agent,
                CancellationToken::new(),
            ))
            .allows()
        };
        let exec = || PermissionKind::Exec {
            command: "cargo check".into(),
            argv: None,
        };
        let edit = |path: &str| PermissionKind::Edit {
            paths: vec![path.into()],
        };
        assert!(decide(exec(), true));
        assert!(decide(edit("src/a.rs"), false));
        assert!(decide(edit("Cargo.toml"), false));
        assert_eq!(gate.denied.load(Ordering::Relaxed), 0);
        assert!(!decide(exec(), false));
        assert!(!decide(edit(".git/hooks/pre-commit"), false));
        assert!(!decide(
            PermissionKind::Network {
                host: "example.com".into()
            },
            true
        ));
        assert_eq!(gate.denied.load(Ordering::Relaxed), 3);
    }
}
