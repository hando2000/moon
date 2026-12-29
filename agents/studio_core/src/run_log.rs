//! The log of one agent run: a JSONL file at `Layout::run_log`, one `LogLine` per line
//! (`FR-SES-06`). Secrets are masked before any text gets here (`SBR-23`).

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "line", rename_all = "snake_case")]
pub enum LogLine {
    /// The first line, exactly once: what the agent was given (`FR-SES-01.AC1`).
    Given {
        at_ms: i64,
        model: String,
        parts: Vec<String>,
        instructions: String,
        prompt: String,
    },
    /// The short log on screen: "Edited src/total.ts", "Ran npm test, 1 failed". Never output.
    Did { at_ms: i64, text: String },
    /// An `agent_spi::AgentEvent` as it came, only for debugging.
    Event {
        at_ms: i64,
        event: serde_json::Value,
    },
    /// One line for each permission request, also for the ones that were allowed (`FR-PERM-05`).
    Permission {
        at_ms: i64,
        what: String,
        /// `allowed`, `asked`, `denied`.
        verdict: String,
        policy: crate::policy::PolicyLine,
        /// Present when the person was asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<bool>,
    },
    /// The last line. Missing means that Moon died in between.
    Ended { at_ms: i64, how: String },
}

/// Skips broken lines: Moon can die while it writes the last one.
pub fn read(text: &str) -> Vec<LogLine> {
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}
