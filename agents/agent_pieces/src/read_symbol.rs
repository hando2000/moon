use std::fmt::Write as _;

use agent_spi::{
    Addition, AgentTool, ModelToolDefinition, PieceId, ResultTransform, ToolCall,
    ToolExecutionContext, ToolPermissionRequirement, ToolResult, TransformContext,
};
use agent_symbols::SymbolResolver;
use anyhow::{Context as _, Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

pub const READ_SYMBOL: &str = "read_symbol";
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Lets settings switch the `read_symbol` tool like any other piece. It changes no results.
pub(crate) struct ReadSymbolSwitch;

#[async_trait]
impl ResultTransform for ReadSymbolSwitch {
    fn id(&self) -> PieceId {
        READ_SYMBOL.into()
    }

    fn applies_to(&self, _: &ToolCall) -> bool {
        false
    }

    async fn transform(
        &self,
        _: &TransformContext,
        _: &ToolCall,
        _: &ToolResult,
    ) -> Result<Option<Addition>> {
        Ok(None)
    }
}

pub(crate) struct ReadSymbolTool {
    pub(crate) resolver: SymbolResolver,
}

#[derive(Deserialize)]
struct ReadSymbolInput {
    path: String,
    symbol: String,
}

#[async_trait]
impl AgentTool for ReadSymbolTool {
    fn definition(&self) -> ModelToolDefinition {
        ModelToolDefinition {
            name: READ_SYMBOL.into(),
            description: "Read one whole function, type or impl block by name, with its doc comments and attributes, including unsaved edits. Name nested symbols with their parents, such as `impl Display for Path::fmt`; the last part is enough when it is unique in the file.".into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "path":{"type":"string","description":"Path relative to the active worktree"},
                    "symbol":{"type":"string"},
                },
                "required":["path","symbol"],
                "additionalProperties":false,
            }),
        }
    }

    fn required_permission(&self) -> ToolPermissionRequirement {
        ToolPermissionRequirement::Read
    }

    fn describe(&self, input: &Value) -> ToolCall {
        ToolCall::ReadFile {
            path: input
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        }
    }

    async fn execute(&self, input: Value, context: &ToolExecutionContext) -> Result<String> {
        let input: ReadSymbolInput = serde_json::from_value(input)?;
        ensure!(
            !context.cancellation.is_cancelled(),
            "IDE tool was cancelled"
        );
        let body = self
            .resolver
            .body(context.working_directory.clone(), input.path, input.symbol)
            .await?;
        let symbol = &body.symbol;
        let mut output = format!(
            "{}:{}-{} {}",
            symbol.path, symbol.start_line, symbol.end_line, symbol.name
        );
        for (line, text) in (symbol.start_line..).zip(&body.lines) {
            if output.len() + text.len() > MAX_OUTPUT_BYTES {
                write!(
                    output,
                    "\n[truncated before line {line}; use read_range for the rest]"
                )
                .context("describing the symbol")?;
                break;
            }
            write!(output, "\n{line}: {text}").context("describing the symbol")?;
        }
        Ok(output)
    }
}
