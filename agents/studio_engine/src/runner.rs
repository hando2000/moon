//! One agent run, from request to `RunEnd` (ADR-22, ADR-28).

use std::{path::PathBuf, sync::Arc, time::Duration};

use agent_spi::{CancellationToken, Harness, RunProfile, ToolServer};
use futures::{channel::mpsc, future::BoxFuture};
use gpui::BackgroundExecutor;
use studio_core::{
    config::AgentWork,
    model::{AgentRunId, ModelChoice, ProjectCommand},
    outcome::RunEnd,
};

use crate::{
    NOT_BUILT,
    commands::Secrets,
    gate::GateAsk,
    prompt::Assembled,
    tool_server::{ToolAnswer, ToolServerHost},
};

pub const SILENCE_LIMIT: Duration = Duration::from_secs(10 * 60);

/// A trusted, prepared, fully decided run. The runner asks the board nothing.
pub struct WorkerRun {
    pub run: AgentRunId,
    pub harness: Arc<dyn Harness>,
    pub model: ModelChoice,
    pub work: AgentWork,
    pub input: Assembled,
    pub worktree: PathBuf,
    pub scratch: PathBuf,
    /// Common git directory of the repository; protected from the agent's commands.
    pub git_directory: PathBuf,
    /// `Surroundings::unreadable` and the `.env*` files of the other projects Studio knows.
    pub unreadable_paths: Vec<PathBuf>,
    pub log: PathBuf,
    pub is_check: bool,
    pub splits_tasks: bool,
    pub writes: Option<studio_core::model::ArtifactFile>,
    pub checks_requirements: Vec<i64>,
    pub approved_commands: Vec<ProjectCommand>,
    pub may_search_web: bool,
    pub secrets: Secrets,
}

/// Tools that need more than this module: supplied by the engine, faked in tests.
pub trait RunTools: Send + Sync + 'static {
    fn run_project_command(
        &self,
        name: studio_core::tools::ProjectCommandName,
    ) -> BoxFuture<'static, ToolAnswer>;
    fn run_in_app(&self, script: PathBuf, record: bool) -> BoxFuture<'static, ToolAnswer>;
}

pub enum RunSignal {
    Started {
        native_session: Option<String>,
    },
    Asks(GateAsk),
    /// "Edited src/total.ts", never output.
    Did(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunReport {
    pub end: RunEnd,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
}

/// Never returns early while a process of the run is alive.
pub async fn run(
    _worker: WorkerRun,
    _tools: Arc<dyn RunTools>,
    _server: Arc<ToolServerHost>,
    _signals: mpsc::UnboundedSender<RunSignal>,
    _stop: CancellationToken,
    _executor: BackgroundExecutor,
) -> RunReport {
    RunReport {
        end: RunEnd::NoOutcome {
            last_text: NOT_BUILT.into(),
        },
        tokens_in: None,
        tokens_out: None,
    }
}

/// What the CLI may use for this kind of work (ADR-24, ADR-27). `server` is `Registration::server`.
pub fn profile(_worker: &WorkerRun, _server: ToolServer) -> RunProfile {
    RunProfile::default()
}
