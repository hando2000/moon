use std::{path::PathBuf, sync::Arc};

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;

use crate::{ActiveSandbox, CancellationToken, ModelToolDefinition, SandboxSelection, ToolCall};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolPermissionRequirement {
    Read,
    Edit,
    Execute,
}

pub struct ToolExecutionContext {
    pub working_directory: PathBuf,
    pub cancellation: CancellationToken,
    pub sandbox_selection: Option<Arc<SandboxSelection>>,
}

impl ToolExecutionContext {
    pub async fn open_sandbox(&self) -> Result<Arc<dyn ActiveSandbox>> {
        let selection = self
            .sandbox_selection
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no sandbox is configured for this native agent"))?;
        selection
            .open(&self.working_directory, &self.cancellation)
            .await
    }
}

#[async_trait]
pub trait AgentTool: Send + Sync + 'static {
    fn definition(&self) -> ModelToolDefinition;
    fn required_permission(&self) -> ToolPermissionRequirement;
    fn describe(&self, input: &Value) -> ToolCall;
    /// Whether every process this tool starts goes through `context.open_sandbox()`. The loop
    /// then decides where the command runs: confined, or, once a person allowed it, unconfined.
    fn runs_commands_in_sandbox(&self) -> bool {
        false
    }
    /// Whether this call asks to run outside the sandbox, which always needs a decision.
    fn requests_unconfined(&self, _input: &Value) -> bool {
        false
    }
    async fn execute(&self, input: Value, context: &ToolExecutionContext) -> Result<String>;
}
