use std::ops::AddAssign;

use serde::{Deserialize, Serialize};

use crate::PieceRun;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
    #[default]
    Provider,
    /// The provider reported nothing for at least one step, so part of the total is a guess.
    Estimated,
}

/// Tokens of one request or one turn. `cached_input` is part of `input`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input: u64,
    pub cached_input: u64,
    pub output: u64,
    pub source: UsageSource,
}

impl TokenUsage {
    pub fn uncached_input(&self) -> u64 {
        self.input.saturating_sub(self.cached_input)
    }
}

impl AddAssign for TokenUsage {
    fn add_assign(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.cached_input = self.cached_input.saturating_add(other.cached_input);
        self.output = self.output.saturating_add(other.output);
        if other.source == UsageSource::Estimated {
            self.source = UsageSource::Estimated;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Stopped,
    /// The turn used all its steps. Its history is kept, so the next prompt continues it.
    Budget,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolEvent {
    pub step: u32,
    pub tool: String,
    pub raw_bytes: u64,
    pub duration_ms: u64,
    /// `None` for a tool that starts no process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandboxed: Option<bool>,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pieces: Vec<PieceRun>,
}

/// Everything measured about one turn. It stays on this machine: the usage popover, the harness
/// settings and the pilot reports all read it, and nothing sends it anywhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnRecord {
    /// Milliseconds since the Unix epoch.
    pub started_at: i64,
    pub ended_at: i64,
    pub model: Option<String>,
    /// The pieces that were on for the turn, whether or not they added anything.
    pub pieces: Vec<crate::PieceId>,
    pub steps: u32,
    pub outcome: TurnOutcome,
    pub usage: TokenUsage,
    /// `None` when the turn ran no check.
    pub check_passed: Option<bool>,
    pub tools: Vec<ToolEvent>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_estimated_step_marks_the_whole_turn_as_estimated() {
        let mut total = TokenUsage {
            input: 100,
            cached_input: 60,
            output: 5,
            source: UsageSource::Provider,
        };
        total += TokenUsage {
            input: 10,
            cached_input: 0,
            output: 1,
            source: UsageSource::Estimated,
        };
        total += TokenUsage::default();
        assert_eq!(total.uncached_input(), 50);
        assert_eq!(total.source, UsageSource::Estimated);
    }
}
