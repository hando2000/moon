//! No process of a run outlives the run or Moon (ADR-33).

use std::path::Path;

use anyhow::{Result, bail};
use studio_core::model::AgentRunId;

use crate::NOT_BUILT;

/// Keep it alive for as long as Moon runs. The operating system closes its pipe when Moon dies.
pub struct Reaper {
    _pipe: std::fs::File,
}

impl Reaper {
    pub fn start(_executable: &Path, _instance: &str) -> Result<Self> {
        bail!(NOT_BUILT)
    }
}

/// Kills every process that carries `MOON_STUDIO_INSTANCE=instance`, or only those of one run, and
/// their descendants. Returns how many. Never touches a process without the marker.
pub fn kill_marked(_instance: &str, _run: Option<AgentRunId>) -> Result<usize> {
    bail!(NOT_BUILT)
}

/// Processes left by earlier launches: they carry a marker of an instance that is not running.
pub fn kill_left_behind(_current_instance: &str) -> Result<usize> {
    bail!(NOT_BUILT)
}

/// Body of the hidden `moon --studio-reaper <instance>`: blocks on stdin, then `kill_marked`.
pub fn reaper_main(_instance: &str) -> Result<()> {
    bail!(NOT_BUILT)
}
