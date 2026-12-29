//! Commands Moon runs itself, always confined (ADR-24).

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use agent_spi::CancellationToken;
use anyhow::{Result, bail};
use studio_core::model::CommandResult;

use crate::NOT_BUILT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    LoopbackOnly,
    /// Only for a command the person approved.
    Internet,
}

#[derive(Clone, Debug)]
pub struct ConfinedCommand {
    /// Run by `/bin/sh -c`.
    pub command: String,
    pub directory: PathBuf,
    /// Besides `directory` and the package manager caches.
    pub writable: Vec<PathBuf>,
    pub environment: BTreeMap<String, String>,
    pub reach: Reach,
    pub limit: Duration,
}

/// `commit` goes into the result, so a stale result can be told from a fresh one. The output is
/// already masked (`SBR-23`).
pub async fn run(
    _command: ConfinedCommand,
    _commit: String,
    _stop: CancellationToken,
) -> Result<CommandResult> {
    bail!(NOT_BUILT)
}

/// Replaces the values of copied secret files and common key shapes with `[secret]`.
#[derive(Clone, Debug, Default)]
pub struct Secrets(pub Vec<String>);

impl Secrets {
    pub fn mask(&self, text: &str) -> String {
        self.0
            .iter()
            .filter(|value| value.len() >= 6)
            .fold(text.to_string(), |text, value| {
                text.replace(value, "[secret]")
            })
    }
}
