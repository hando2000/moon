use std::{collections::VecDeque, path::Path, sync::Arc};

use agent_spi::{
    CancellationToken, Model, ModelCompletionRequest, ModelFinishReason, ModelProvider,
    ModelStreamChunk, ModelToolCall, TokenUsage,
};
use anyhow::{Context as _, Result, anyhow, ensure};
use async_trait::async_trait;
use futures::{
    StreamExt as _,
    stream::{self, BoxStream},
};
use parking_lot::Mutex;
use plugin_agent_native_dsh::RequestRejected;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What the model answered to one request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedReply {
    /// How many messages the request had. Their text is not compared, because command output
    /// holds times that change with every run.
    pub messages: usize,
    pub chunks: Vec<RecordedChunk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RecordedError>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecordedChunk {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    Usage {
        usage: TokenUsage,
    },
    Finished {
        reason: RecordedFinish,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedFinish {
    Stop,
    ToolCalls,
    Length,
    ContentFilter,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedError {
    pub message: String,
    /// Set when the provider refused the request because of what it contains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_status: Option<u16>,
}

impl RecordedChunk {
    fn record(chunk: &ModelStreamChunk) -> Self {
        match chunk {
            ModelStreamChunk::TextDelta(text) => Self::Text { text: text.clone() },
            ModelStreamChunk::ReasoningDelta(text) => Self::Reasoning { text: text.clone() },
            ModelStreamChunk::ToolCall(call) => Self::ToolCall {
                id: call.id.clone(),
                name: call.name.clone(),
                input: call.input.clone(),
            },
            ModelStreamChunk::Usage(usage) => Self::Usage { usage: *usage },
            ModelStreamChunk::Finished(reason) => Self::Finished {
                reason: match reason {
                    ModelFinishReason::Stop => RecordedFinish::Stop,
                    ModelFinishReason::ToolCalls => RecordedFinish::ToolCalls,
                    ModelFinishReason::Length => RecordedFinish::Length,
                    ModelFinishReason::ContentFilter => RecordedFinish::ContentFilter,
                },
            },
        }
    }

    fn replay(self) -> ModelStreamChunk {
        match self {
            Self::Text { text } => ModelStreamChunk::TextDelta(text),
            Self::Reasoning { text } => ModelStreamChunk::ReasoningDelta(text),
            Self::ToolCall { id, name, input } => {
                ModelStreamChunk::ToolCall(ModelToolCall { id, name, input })
            }
            Self::Usage { usage } => ModelStreamChunk::Usage(usage),
            Self::Finished { reason } => ModelStreamChunk::Finished(match reason {
                RecordedFinish::Stop => ModelFinishReason::Stop,
                RecordedFinish::ToolCalls => ModelFinishReason::ToolCalls,
                RecordedFinish::Length => ModelFinishReason::Length,
                RecordedFinish::ContentFilter => ModelFinishReason::ContentFilter,
            }),
        }
    }
}

impl RecordedError {
    fn record(error: &anyhow::Error) -> Self {
        Self {
            message: util::redact::redact_secrets(&format!("{error:#}")),
            rejected_status: error
                .downcast_ref::<RequestRejected>()
                .map(|rejected| rejected.status),
        }
    }

    fn replay(self) -> anyhow::Error {
        match self.rejected_status {
            Some(status) => RequestRejected {
                provider: "The recorded provider",
                status,
            }
            .into(),
            None => anyhow!(self.message),
        }
    }
}

impl RecordedReply {
    /// Whether the connection or the provider failed, as opposed to the model or the request.
    fn is_provider_failure(&self) -> bool {
        match &self.error {
            Some(error) => error.rejected_status.is_none(),
            None => !self
                .chunks
                .iter()
                .any(|chunk| matches!(chunk, RecordedChunk::Finished { .. })),
        }
    }
}

/// Whether an outage ended the run. The loop stops at the first reply that breaks off, so only
/// the last one can show it.
pub fn ended_by_provider_failure(replies: &[RecordedReply]) -> bool {
    replies
        .last()
        .is_some_and(RecordedReply::is_provider_failure)
}

/// Passes requests to a provider and keeps what it answers.
pub struct RecordingProvider {
    provider: Arc<dyn ModelProvider>,
    replies: Arc<Mutex<Vec<RecordedReply>>>,
}

impl RecordingProvider {
    pub fn new(provider: Arc<dyn ModelProvider>) -> Self {
        Self {
            provider,
            replies: Arc::default(),
        }
    }

    pub fn replies(&self) -> Vec<RecordedReply> {
        self.replies.lock().clone()
    }
}

#[async_trait]
impl ModelProvider for RecordingProvider {
    fn provider_id(&self) -> &str {
        self.provider.provider_id()
    }

    async fn list_models(&self, force_refresh: bool) -> Result<Vec<Model>> {
        self.provider.list_models(force_refresh).await
    }

    async fn stream_completion(
        &self,
        request: ModelCompletionRequest,
        cancellation: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelStreamChunk>>> {
        let index = {
            let mut replies = self.replies.lock();
            replies.push(RecordedReply {
                messages: request.messages.len(),
                ..Default::default()
            });
            replies.len() - 1
        };
        let replies = self.replies.clone();
        let update = move |change: &dyn Fn(&mut RecordedReply)| {
            if let Some(reply) = replies.lock().get_mut(index) {
                change(reply);
            }
        };
        match self.provider.stream_completion(request, cancellation).await {
            Ok(stream) => Ok(stream
                .inspect(move |chunk| match chunk {
                    Ok(chunk) => {
                        update(&|reply| reply.chunks.push(RecordedChunk::record(chunk)));
                    }
                    Err(error) => {
                        update(&|reply| {
                            // What follows a complete reply costs at most its usage report.
                            if reply.is_provider_failure() {
                                reply.error = Some(RecordedError::record(error));
                            }
                        });
                    }
                })
                .boxed()),
            Err(error) => {
                update(&|reply| reply.error = Some(RecordedError::record(&error)));
                Err(error)
            }
        }
    }
}

/// Answers requests from a recording, in order.
pub struct ReplayProvider {
    state: Mutex<ReplayState>,
}

struct ReplayState {
    replies: VecDeque<RecordedReply>,
    divergence: Option<String>,
}

impl ReplayProvider {
    pub fn new(replies: Vec<RecordedReply>) -> Self {
        Self {
            state: Mutex::new(ReplayState {
                replies: replies.into(),
                divergence: None,
            }),
        }
    }

    /// Fails when the run did not make exactly the recorded requests, because its result then
    /// says nothing about the recorded one.
    pub fn finish(&self) -> Result<()> {
        let state = self.state.lock();
        if let Some(divergence) = &state.divergence {
            return Err(anyhow!(divergence.clone()));
        }
        ensure!(
            state.replies.is_empty(),
            "the run ended with {} recorded replies left",
            state.replies.len()
        );
        Ok(())
    }

    fn next_reply(&self, messages: usize) -> Result<RecordedReply> {
        let mut state = self.state.lock();
        let divergence = match state.replies.pop_front() {
            Some(reply) if reply.messages == messages => return Ok(reply),
            Some(reply) => format!(
                "the request has {messages} messages, but {} were recorded",
                reply.messages
            ),
            None => "the run asked for more replies than were recorded".to_string(),
        };
        state.divergence = Some(divergence.clone());
        Err(anyhow!(divergence))
    }
}

#[async_trait]
impl ModelProvider for ReplayProvider {
    fn provider_id(&self) -> &str {
        "replay"
    }

    async fn list_models(&self, _: bool) -> Result<Vec<Model>> {
        Ok(Vec::new())
    }

    async fn stream_completion(
        &self,
        request: ModelCompletionRequest,
        _: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelStreamChunk>>> {
        let reply = self.next_reply(request.messages.len())?;
        let error = reply.error.map(RecordedError::replay);
        if reply.chunks.is_empty()
            && let Some(error) = error
        {
            return Err(error);
        }
        Ok(stream::iter(
            reply
                .chunks
                .into_iter()
                .map(|chunk| Ok(chunk.replay()))
                .chain(error.map(Err)),
        )
        .boxed())
    }
}

pub fn read_recording(path: &Path) -> Result<Vec<RecordedReply>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading the recording {}", path.display()))?;
    crate::parse_json_lines(&text).with_context(|| format!("reading {}", path.display()))
}

pub fn write_recording(path: &Path, replies: &[RecordedReply]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = String::new();
    for reply in replies {
        text.push_str(&serde_json::to_string(reply)?);
        text.push('\n');
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(messages: usize) -> ModelCompletionRequest {
        ModelCompletionRequest {
            settings: Default::default(),
            messages: vec![agent_spi::ModelMessage::User("x".into()); messages],
            tools: Vec::new(),
        }
    }

    fn drain(
        provider: &dyn ModelProvider,
        messages: usize,
    ) -> Result<Vec<Result<ModelStreamChunk>>> {
        futures::executor::block_on(async {
            Ok(provider
                .stream_completion(request(messages), CancellationToken::new())
                .await?
                .collect()
                .await)
        })
    }

    fn reply(messages: usize, chunks: Vec<RecordedChunk>) -> RecordedReply {
        RecordedReply {
            messages,
            chunks,
            error: None,
        }
    }

    fn finished() -> RecordedChunk {
        RecordedChunk::Finished {
            reason: RecordedFinish::Stop,
        }
    }

    #[test]
    fn recording_a_replay_gives_the_same_recording() {
        let broken = RecordedReply {
            error: Some(RecordedError {
                message: "connection lost".into(),
                rejected_status: None,
            }),
            ..reply(3, vec![RecordedChunk::Text { text: "ha".into() }])
        };
        let rejected = RecordedReply {
            error: Some(RecordedError {
                message: "The recorded provider request failed (HTTP 400)".into(),
                rejected_status: Some(400),
            }),
            ..reply(5, Vec::new())
        };
        let original = vec![
            reply(
                1,
                vec![
                    RecordedChunk::Reasoning { text: "hm".into() },
                    RecordedChunk::ToolCall {
                        id: "a".into(),
                        name: "search".into(),
                        input: serde_json::json!({"pattern": "x"}),
                    },
                    RecordedChunk::Finished {
                        reason: RecordedFinish::ToolCalls,
                    },
                    RecordedChunk::Usage {
                        usage: TokenUsage {
                            input: 9,
                            cached_input: 4,
                            output: 2,
                            ..Default::default()
                        },
                    },
                ],
            ),
            broken,
            rejected,
        ];
        let replay = Arc::new(ReplayProvider::new(original.clone()));
        let recorder = RecordingProvider::new(replay.clone());
        assert_eq!(drain(&recorder, 1).expect("stream").len(), 4);
        assert!(!ended_by_provider_failure(&recorder.replies()));
        assert!(
            drain(&recorder, 3)
                .expect("stream")
                .last()
                .is_some_and(Result::is_err)
        );
        assert!(ended_by_provider_failure(&recorder.replies()));
        let error = drain(&recorder, 5).err().expect("rejected");
        assert!(error.is::<RequestRejected>());
        assert!(
            !ended_by_provider_failure(&recorder.replies()),
            "a request the provider refuses is the run's own failure"
        );
        replay.finish().expect("every reply was used");
        assert_eq!(recorder.replies(), original);

        let folder = tempfile::tempdir().expect("folder");
        let path = folder.path().join("a/b.jsonl");
        write_recording(&path, &original).expect("write");
        assert_eq!(read_recording(&path).expect("read"), original);
    }

    #[test]
    fn a_run_that_leaves_the_recording_is_reported() {
        let provider = ReplayProvider::new(vec![reply(1, vec![finished()])]);
        assert!(provider.finish().is_err(), "a reply is left");
        assert!(drain(&provider, 2).is_err());
        assert!(provider.finish().is_err(), "the message count differs");

        let provider = ReplayProvider::new(vec![reply(1, vec![finished()])]);
        assert!(drain(&provider, 1).is_ok());
        assert!(provider.finish().is_ok());
        assert!(drain(&provider, 3).is_err());
        assert!(provider.finish().is_err(), "more requests than replies");
    }
}
