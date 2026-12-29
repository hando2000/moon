//! `StudioGate`: the permission gate of one agent run (ADR-24).

use std::path::{Path, PathBuf};

use agent_spi::{
    AgentMode, CancellationToken, PermissionDecision, PermissionGate, PermissionRequest,
};
use anyhow::{Result, bail};
use futures::channel::{mpsc, oneshot};
use studio_core::{
    model::AllowCard,
    policy::{Action, ChangedFile, Territory, Verdict},
};

use crate::{NOT_BUILT, git::DiffFile};

/// A request that needs the person. The gate waits on `answer` for as long as it takes; dropping
/// the sender means `Cancelled`.
pub struct GateAsk {
    pub card: AllowCard,
    pub answer: oneshot::Sender<bool>,
}

/// One line of the run log for every request, also for the ones that were allowed.
#[derive(Clone, Debug)]
pub struct GateRecord {
    pub what: String,
    pub verdict: Verdict,
}

pub struct StudioGate {
    pub territory: Territory,
    /// Exact command strings from `approved_commands`.
    pub approved_commands: Vec<String>,
    pub asks: mpsc::UnboundedSender<GateAsk>,
    pub records: mpsc::UnboundedSender<GateRecord>,
}

/// Turns a request into an `Action`: real paths, `PP-10` commands, secrets, tools hidden in
/// `PermissionKind::Other`.
pub fn read_request(_request: &PermissionRequest) -> Action {
    Action::Unknown {
        title: NOT_BUILT.into(),
    }
}

#[async_trait::async_trait]
impl PermissionGate for StudioGate {
    async fn decide(
        &self,
        _request: PermissionRequest,
        _mode: AgentMode,
        _cancel: CancellationToken,
    ) -> PermissionDecision {
        PermissionDecision::Deny {
            reason: Some(NOT_BUILT.into()),
        }
    }
}

/// Kinds for `policy::audit`. Reads both sides of `package.json` and of the other manifests to
/// tell a new library from a new script (`PP-04` against `PP-05`).
pub async fn classify_changes(
    _worktree: &Path,
    _since: &str,
    _files: &[DiffFile],
) -> Result<Vec<ChangedFile>> {
    bail!(NOT_BUILT)
}

/// `true` for the paths of `SBR-23`: `.env*`, keys, credential files.
pub fn is_secret(_path: &PathBuf) -> bool {
    true
}
