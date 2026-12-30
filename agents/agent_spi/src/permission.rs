use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use gpui::App;
use moon_kernel::SharedServiceKey;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{AgentProfileId, CancellationToken};

/// The three modes the main UI offers (Q3). The CLI permission modes stay behind
/// Settings › Agents › Advanced as [`crate::PermissionMode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    Ask,
    #[default]
    Edit,
    Agent,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PermissionRequest {
    /// Unique within the session; the adapter generates it.
    pub request_id: String,
    pub session_id: String,
    pub provider: AgentProfileId,
    /// Lets a toast or notification focus the right tool row (AC-08.1).
    pub tool_use_id: Option<String>,
    pub kind: PermissionKind,
    pub cwd: PathBuf,
    /// Moon will run this command itself, inside an OS sandbox that has no network and can only
    /// write where the sandbox policy allows. Never set for a command an external CLI runs.
    #[serde(default)]
    pub contained: bool,
}

impl PermissionRequest {
    pub fn new(
        request_id: impl Into<String>,
        session_id: impl Into<String>,
        provider: AgentProfileId,
        kind: PermissionKind,
        cwd: PathBuf,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            session_id: session_id.into(),
            provider,
            tool_use_id: None,
            kind,
            cwd,
            contained: false,
        }
    }

    pub fn contained(mut self, contained: bool) -> Self {
        self.contained = contained;
        self
    }

    pub fn with_tool_use_id(mut self, tool_use_id: impl Into<String>) -> Self {
        self.tool_use_id = Some(tool_use_id.into());
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub enum PermissionKind {
    /// `argv` is set when the CLI already split the command.
    Exec {
        command: String,
        argv: Option<Vec<String>>,
    },
    /// The intent to write: the broker captures every path's baseline before allowing it (P3).
    Edit {
        paths: Vec<PathBuf>,
    },
    Network {
        host: String,
    },
    Mcp {
        server: String,
        tool: String,
    },
    /// Not a permission (UC-04 A2): the question moves to the composer.
    Question {
        prompt: String,
    },
    Other {
        title: String,
        detail: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways(CommandPattern),
    Deny { reason: Option<String> },
    Cancelled,
}

impl PermissionDecision {
    pub fn allows(&self) -> bool {
        matches!(self, Self::AllowOnce | Self::AllowAlways(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommandPattern {
    pub argv_prefix: Vec<String>,
}

/// Decides every permission request from every provider (ADR-06).
///
/// Contract (03 §2.1, checked by `agent_spi::contract_tests::permission_gate`):
/// - P1: never allows because time passed; only `cancel` ends the wait, with `Cancelled`.
/// - P2: `AllowAlways` only for a simple `Exec`, never for `Edit`, compound, destructive or
///   out-of-workspace commands.
/// - P3: for `Edit` in Edit or Agent mode, every path's baseline is durable before `AllowOnce`;
///   Ask mode denies edits.
/// - P5: an edit to a path that other tools execute or take configuration from (build scripts,
///   Cargo manifests and configuration, crates that run during a build, Git metadata, hooks and
///   CI, agent settings) always asks.
/// - P7: a command runs without asking only in Agent mode, inside the project, when the sandbox can
///   contain it and either the request is `contained` or an allowlist rule matches it. Commands
///   that need the network, are destructive, compound or unknown always ask. Rules do not apply
///   when the agent's commands should have been contained but the sandbox is unavailable. An
///   approved P5 edit pauses every rule of the project, also in later turns, other sessions and
///   after a restart, each until the person approves a command that rule covers.
/// - P6: with no gate, adapters deny `Exec`, `Edit`, `Network` and `Mcp` instead of allowing.
///
/// A run of Moon Studio brings its own gate in `RunControls::permission_gate`. It keeps P1, P2 and
/// P6. Inside the thread's worktree, ADR-24 takes the place of three of them: P3, because git has
/// the original of every file; P5, because Moon looks at the whole diff and asks before it commits;
/// and P7, because the sandbox of the CLI confines the commands. No other gate is affected. What a
/// Studio agent may never do, such as publish, is denied without a question.
#[async_trait]
pub trait PermissionGate: Send + Sync + 'static {
    async fn decide(
        &self,
        request: PermissionRequest,
        mode: AgentMode,
        cancel: CancellationToken,
    ) -> PermissionDecision;
}

pub const PERMISSION_GATE_SERVICE: SharedServiceKey<dyn PermissionGate> =
    SharedServiceKey::new("moon.agent.permission_gate");

pub fn permission_gate(cx: &App) -> Option<Arc<dyn PermissionGate>> {
    moon_kernel::PluginRegistry::try_global(cx)
        .and_then(|kernel| kernel.try_shared(&PERMISSION_GATE_SERVICE))
}

/// What an adapter does when no gate is available (P6).
pub fn decision_without_gate(kind: &PermissionKind) -> PermissionDecision {
    match kind {
        PermissionKind::Exec { .. }
        | PermissionKind::Edit { .. }
        | PermissionKind::Network { .. }
        | PermissionKind::Mcp { .. } => PermissionDecision::Deny {
            reason: Some("Moon's permission broker is not ready.".into()),
        },
        PermissionKind::Question { .. } | PermissionKind::Other { .. } => {
            PermissionDecision::Deny { reason: None }
        }
    }
}
