//! Measures whether the harness pieces help: runs the native agent on tasks from this
//! repository's history, with different pieces on, and applies the rule that was written down
//! before any run.

mod checkout;
mod recording;
mod report;
mod runner;
mod statistics;
mod task;

use anyhow::{Context as _, Result};
use serde::de::DeserializeOwned;

pub use checkout::{CheckOutcome, Checkout, Confinement};
pub use recording::{
    RecordedChunk, RecordedError, RecordedFinish, RecordedReply, RecordingProvider, ReplayProvider,
    ended_by_provider_failure, read_recording, write_recording,
};
pub use report::{ReportInput, render};
pub use runner::{
    Branch, CheckStep, EvalApp, ModelSource, PlannedRun, RunOptions, RunRecord, RunSource, plan,
    read_records, run_task, validate_task,
};
pub use statistics::{
    BOOTSTRAP_SEED, Comparison, Decision, Estimate, compare, decide, paired_bootstrap,
};
pub use task::{CheckFile, CheckFileMode, Task, TaskSet, Validation};

/// The variable Moon's native agent also reads its key from in debug builds.
pub const API_KEY_VARIABLE: &str = "MOON_NATIVE_DEEPSEEK_API_KEY";

pub(crate) fn parse_json_lines<T: DeserializeOwned>(text: &str) -> Result<Vec<T>> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            serde_json::from_str(line).with_context(|| format!("line {}", index + 1))
        })
        .collect()
}

#[cfg(test)]
mod tests;
