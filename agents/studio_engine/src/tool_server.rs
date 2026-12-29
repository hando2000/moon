//! The MCP server each CLI talks to (ADR-28).

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_spi::ToolServer;
use anyhow::{Result, bail};
use futures::future::BoxFuture;
use serde_json::Value;
use studio_core::{model::AgentRunId, tools::ToolSpec};

use crate::NOT_BUILT;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolAnswer {
    pub text: String,
    /// The agent sees the text and may try again. Not a protocol error.
    pub is_error: bool,
}

/// One per run. Implemented by the worker runner, by Main Agent and by tests.
pub trait ToolHandler: Send + Sync + 'static {
    fn tools(&self) -> Vec<ToolSpec>;
    fn call(&self, name: String, arguments: Value) -> BoxFuture<'static, ToolAnswer>;
}

pub struct ToolServerHost {
    pub socket: PathBuf,
    pub executable: PathBuf,
    /// Value of `MOON_STUDIO_INSTANCE` for this launch of Moon.
    pub instance: String,
}

impl ToolServerHost {
    /// Opens the socket with mode 0600. `executable` is `std::env::current_exe()`, or the binary
    /// under test.
    pub fn start(_directory: &Path, _executable: PathBuf, _instance: String) -> Result<Arc<Self>> {
        bail!(NOT_BUILT)
    }
    /// Makes a token for one run. The token stops working when the registration is dropped.
    pub fn serve(
        self: &Arc<Self>,
        _run: Option<AgentRunId>,
        _handler: Arc<dyn ToolHandler>,
    ) -> Result<Registration> {
        bail!(NOT_BUILT)
    }
}

pub struct Registration {
    /// Goes into `RunProfile::tool_server` unchanged.
    pub server: ToolServer,
    _revoke: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(revoke) = self._revoke.take() {
            revoke();
        }
    }
}

/// Body of the hidden `moon --studio-tools <socket>`: MCP on stdio, JSON lines on the socket.
pub fn relay_main(_socket: &Path) -> Result<()> {
    bail!(NOT_BUILT)
}
