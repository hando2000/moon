//! What a project needs before a thread can run in it (`FR-SETUP-02`, `FR-SETUP-03`,
//! `FR-CARD-12`).

use std::path::Path;

use agent_spi::CancellationToken;
use anyhow::{Result, bail};
use studio_core::model::{CardBody, CommandResult, Project};

use crate::{NOT_BUILT, commands::Secrets, git::Git};

/// Builds `CardBody::Project`. Reads files only; runs nothing from the project.
pub async fn guess(_git: &Git, _opened: &Path) -> Result<CardBody> {
    bail!(NOT_BUILT)
}

/// SHA-256 over every script in the repository that `command` leads to (`FR-PERM-02.AC3`).
pub async fn fingerprint(_root: &Path, _command: &str) -> Result<String> {
    bail!(NOT_BUILT)
}

#[derive(Debug)]
pub enum Prepared {
    Ready(Secrets),
    /// The install command failed (`FR-SETUP-03.AC5`).
    InstallFailed(CommandResult),
}

/// Copies the listed ignored files into the worktree and installs the libraries.
pub async fn prepare(
    _worktree: &Path,
    _project: &Project,
    _stop: CancellationToken,
) -> Result<Prepared> {
    bail!(NOT_BUILT)
}
