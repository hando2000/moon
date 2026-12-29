//! Starts the project's app, runs a browser script against it, closes it (ADR-31, ADR-32).

use std::path::{Path, PathBuf};

use agent_spi::CancellationToken;
use anyhow::{Result, bail};
use studio_core::{model::ProjectCommand, recording::RunnerResult};

use crate::{NOT_BUILT, commands::Secrets};

#[derive(Clone, Debug)]
pub struct AppRun {
    pub worktree: PathBuf,
    pub commit: String,
    pub start: ProjectCommand,
    /// Inside the scratch directory: an ES module that exports `parts` (ADR-32).
    pub script: PathBuf,
    /// Where screenshots go: a numbered directory in the scratch folder, so that the agent can
    /// look at them. The engine copies it, with the script, to `Layout::evidence` afterwards.
    pub evidence: PathBuf,
    /// `MOON_STUDIO_DATA_DIR` of the app.
    pub app_data: PathBuf,
    pub record_into: Option<PathBuf>,
}

/// Each one is a different sentence for QA or for the person (`FR-REC-04`).
#[derive(Debug)]
pub enum AppRunFailed {
    NoBrowser { sentence: String },
    AppDidNotStart { log_tail: String },
    ScriptBroken { message: String },
    Other(anyhow::Error),
}

pub async fn run(
    _request: AppRun,
    _browser: &BrowserTools,
    _secrets: &Secrets,
    _stop: CancellationToken,
) -> Result<RunnerResult, AppRunFailed> {
    Err(AppRunFailed::Other(anyhow::anyhow!(NOT_BUILT)))
}

/// `playwright-core` and a browser under `Layout::browser_tools`.
#[derive(Clone, Debug)]
pub struct BrowserTools {
    pub node: PathBuf,
    pub runner: PathBuf,
    pub browser: PathBuf,
}

impl BrowserTools {
    /// `Ok(None)` when something has to be downloaded first.
    pub async fn find(_directory: &Path) -> Result<Option<Self>> {
        bail!(NOT_BUILT)
    }
    pub async fn install(_directory: &Path) -> Result<Self> {
        bail!(NOT_BUILT)
    }
}
