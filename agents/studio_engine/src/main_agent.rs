//! One message, one short CLI turn (ADR-21).

use std::{path::PathBuf, sync::Arc};

use agent_spi::{CancellationToken, Harness};
use futures::channel::{mpsc, oneshot};
use studio_core::{
    board::Board,
    config::Setup,
    model::{MessageId, ModelChoice, ProjectId},
    tools::MainAgentCall,
};

use crate::{NOT_BUILT, tool_server::ToolServerHost};

/// Pure. At most 30,000 tokens, counted as characters divided by three (`SNFR-13`).
pub fn context(_board: &Board, _setup: &Setup, _project: ProjectId, _message: MessageId) -> String {
    String::new()
}

/// A checked call. The engine turns it into an `Event` and answers with one short sentence, or
/// with an error the model can act on.
pub struct Request {
    pub call: MainAgentCall,
    pub answer: oneshot::Sender<Result<String, String>>,
}

/// What Moon refuses before the engine sees the call: words that are not in the message, a route
/// out of order, a Studio of a later release, a card that is not open.
pub fn check(
    _call: &MainAgentCall,
    _board: &Board,
    _setup: &Setup,
    _message: MessageId,
) -> Result<(), String> {
    Err(NOT_BUILT.into())
}

#[derive(Debug)]
pub enum Turn {
    Replied { text: String },
    Failed { sentence: String },
}

pub struct TurnInput {
    pub harness: Arc<dyn Harness>,
    pub model: ModelChoice,
    pub context: String,
    pub images: Vec<PathBuf>,
    pub log: PathBuf,
}

pub async fn turn(
    _input: TurnInput,
    _server: Arc<ToolServerHost>,
    _requests: mpsc::UnboundedSender<Request>,
    _stop: CancellationToken,
) -> Turn {
    Turn::Failed {
        sentence: NOT_BUILT.into(),
    }
}
