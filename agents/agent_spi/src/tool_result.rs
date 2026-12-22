use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use async_trait::async_trait;
use futures::FutureExt as _;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::{CancellationToken, ToolCall};

/// Names one switchable part of the harness, such as `"enclosing_symbols"`. Settings and saved
/// measurements use it, so it must not change once released.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PieceId(pub Arc<str>);

impl From<&str> for PieceId {
    fn from(id: &str) -> Self {
        Self(id.into())
    }
}

/// Text a piece added after a tool's own output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Annotation {
    pub piece: PieceId,
    pub title: String,
    pub text: String,
    /// An estimate: providers only report totals for a whole request.
    pub added_tokens: u64,
}

/// What a tool returned, and what pieces added to it.
///
/// The tool's own output cannot be changed after construction, so switching every piece off
/// always gives the model the original bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolResult {
    raw: String,
    is_error: bool,
    annotations: Vec<Annotation>,
}

impl ToolResult {
    pub fn new(raw: String, is_error: bool) -> Self {
        Self {
            raw,
            is_error,
            annotations: Vec::new(),
        }
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn is_error(&self) -> bool {
        self.is_error
    }

    pub fn annotations(&self) -> &[Annotation] {
        &self.annotations
    }

    /// The text that enters the conversation history. Additions only ever follow the original
    /// output, which keeps the prompt prefix the provider has cached unchanged.
    pub fn model_view(&self) -> String {
        let mut view = self.raw.clone();
        for annotation in &self.annotations {
            view.push_str("\n\n[added by Moon: ");
            view.push_str(&annotation.title);
            view.push_str("]\n");
            view.push_str(&annotation.text);
        }
        view
    }
}

/// Text a piece wants to add after a tool's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Addition {
    pub title: String,
    pub text: String,
}

pub struct TransformContext {
    pub working_directory: PathBuf,
    pub cancellation: CancellationToken,
    pub deadline: Duration,
    pub max_tokens: u64,
}

#[async_trait]
pub trait ResultTransform: Send + Sync + 'static {
    fn id(&self) -> PieceId;
    fn applies_to(&self, call: &ToolCall) -> bool;
    /// Returns text to add, or `None` when the piece has nothing to say. An error or a missed
    /// deadline drops the addition and leaves the tool's result as it was.
    async fn transform(
        &self,
        context: &TransformContext,
        call: &ToolCall,
        result: &ToolResult,
    ) -> Result<Option<Addition>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PieceOutcome {
    Applied,
    NothingToAdd,
    TimedOut,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PieceRun {
    pub piece: PieceId,
    pub outcome: PieceOutcome,
    pub duration_ms: u64,
    pub added_tokens: u64,
}

/// Four bytes per token is the usual estimate for code and English text.
pub fn estimate_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
}

fn truncate_to_tokens(text: &mut String, max_tokens: u64) {
    const MARKER: &str = "\n[truncated]";
    if estimate_tokens(text) <= max_tokens {
        return;
    }
    let budget = (max_tokens as usize)
        .saturating_mul(4)
        .saturating_sub(MARKER.len());
    let mut end = budget.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(MARKER);
}

/// Runs the pieces that apply to `call` in order. Never fails: a tool's result reaches the model
/// whatever its pieces do.
pub async fn apply_transforms(
    transforms: &[Arc<dyn ResultTransform>],
    context: &TransformContext,
    call: &ToolCall,
    mut result: ToolResult,
) -> (ToolResult, Vec<PieceRun>) {
    let mut runs = Vec::new();
    for transform in transforms {
        if !transform.applies_to(call) {
            continue;
        }
        let piece = transform.id();
        let started_at = Instant::now();
        let addition = {
            let work = transform.transform(context, call, &result).fuse();
            // This runs outside GPUI, so there is no executor to ask for a timer.
            #[allow(clippy::disallowed_methods)]
            let timeout = smol::Timer::after(context.deadline).fuse();
            let cancelled = context.cancellation.cancelled().fuse();
            futures::pin_mut!(work, timeout, cancelled);
            futures::select_biased! {
                () = cancelled => None,
                addition = work => Some(addition),
                _ = timeout => None,
            }
        };
        let mut added_tokens = 0;
        let outcome = match addition {
            None => PieceOutcome::TimedOut,
            Some(Err(error)) => {
                log::warn!("harness piece {} failed: {error:#}", piece.0);
                PieceOutcome::Failed
            }
            Some(Ok(None)) => PieceOutcome::NothingToAdd,
            Some(Ok(Some(mut addition))) => {
                truncate_to_tokens(&mut addition.text, context.max_tokens);
                added_tokens = estimate_tokens(&addition.text);
                result.annotations.push(Annotation {
                    piece: piece.clone(),
                    title: addition.title,
                    text: addition.text,
                    added_tokens,
                });
                PieceOutcome::Applied
            }
        };
        runs.push(PieceRun {
            piece,
            outcome,
            duration_ms: started_at.elapsed().as_millis() as u64,
            added_tokens,
        });
    }
    (result, runs)
}

/// How far a piece has come. Moving a piece between stages is a change of default, not of code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PieceStage {
    /// Off unless the person turns it on, because no measurement supports it yet.
    Trying,
    /// Passed its gate, so it is on by default.
    Default,
}

#[derive(Clone)]
pub struct RegisteredPiece {
    pub title: &'static str,
    pub description: &'static str,
    pub stage: PieceStage,
    pub transform: Arc<dyn ResultTransform>,
}

#[derive(Default)]
pub struct PieceRegistry(RwLock<BTreeMap<PieceId, RegisteredPiece>>);

impl PieceRegistry {
    pub fn insert(&self, piece: RegisteredPiece) {
        self.0.write().insert(piece.transform.id(), piece);
    }

    pub fn remove(&self, id: &PieceId) -> bool {
        self.0.write().remove(id).is_some()
    }

    pub fn pieces(&self) -> Vec<RegisteredPiece> {
        self.0.read().values().cloned().collect()
    }

    /// The pieces to run for a turn. `choice` returns what settings say about a piece, or `None`
    /// to use its stage's default.
    pub fn enabled(
        &self,
        choice: impl Fn(&PieceId) -> Option<bool>,
    ) -> Vec<Arc<dyn ResultTransform>> {
        self.0
            .read()
            .iter()
            .filter(|(id, piece)| choice(id).unwrap_or(piece.stage == PieceStage::Default))
            .map(|(_, piece)| piece.transform.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    enum Behavior {
        Add(&'static str),
        Nothing,
        Fail,
        Hang,
    }

    struct Piece(&'static str, Behavior);

    #[async_trait]
    impl ResultTransform for Piece {
        fn id(&self) -> PieceId {
            self.0.into()
        }
        fn applies_to(&self, call: &ToolCall) -> bool {
            matches!(call, ToolCall::Search { .. })
        }
        async fn transform(
            &self,
            _: &TransformContext,
            _: &ToolCall,
            _: &ToolResult,
        ) -> Result<Option<Addition>> {
            match self.1 {
                Behavior::Add(text) => Ok(Some(Addition {
                    title: self.0.into(),
                    text: text.into(),
                })),
                Behavior::Nothing => Ok(None),
                Behavior::Fail => anyhow::bail!("broken"),
                Behavior::Hang => futures::future::pending().await,
            }
        }
    }

    fn run(pieces: Vec<Piece>, call: &ToolCall, max_tokens: u64) -> (ToolResult, Vec<PieceRun>) {
        let transforms = pieces
            .into_iter()
            .map(|piece| Arc::new(piece) as Arc<dyn ResultTransform>)
            .collect::<Vec<_>>();
        let context = TransformContext {
            working_directory: PathBuf::new(),
            cancellation: CancellationToken::new(),
            deadline: Duration::from_millis(20),
            max_tokens,
        };
        futures::executor::block_on(apply_transforms(
            &transforms,
            &context,
            call,
            ToolResult::new("raw output".into(), false),
        ))
    }

    fn search() -> ToolCall {
        ToolCall::Search {
            pattern: "x".into(),
            path: None,
        }
    }

    #[test]
    fn a_broken_or_slow_piece_leaves_the_original_bytes() {
        let (result, runs) = run(
            vec![
                Piece("fail", Behavior::Fail),
                Piece("hang", Behavior::Hang),
                Piece("nothing", Behavior::Nothing),
            ],
            &search(),
            100,
        );
        assert_eq!(result.model_view(), "raw output");
        assert_eq!(
            runs.iter().map(|run| run.outcome).collect::<Vec<_>>(),
            [
                PieceOutcome::Failed,
                PieceOutcome::TimedOut,
                PieceOutcome::NothingToAdd
            ]
        );
    }

    #[test]
    fn additions_follow_the_original_output_and_are_labelled() {
        let (result, _) = run(
            vec![Piece("symbols", Behavior::Add("fn main"))],
            &search(),
            100,
        );
        assert_eq!(
            result.model_view(),
            "raw output\n\n[added by Moon: symbols]\nfn main"
        );
        assert_eq!(result.raw(), "raw output");
    }

    #[test]
    fn additions_are_cut_to_their_budget_at_a_character_boundary() {
        let (result, runs) = run(
            vec![Piece(
                "long",
                Behavior::Add("đường đường đường đường đường đường"),
            )],
            &search(),
            8,
        );
        assert!(runs[0].added_tokens <= 8);
        assert!(result.model_view().ends_with("[truncated]"));
    }

    #[test]
    fn pieces_skip_other_tools() {
        let (result, runs) = run(
            vec![Piece("symbols", Behavior::Add("fn main"))],
            &ToolCall::Exec {
                command: "ls".into(),
            },
            100,
        );
        assert_eq!(result.model_view(), "raw output");
        assert!(runs.is_empty());
    }

    #[test]
    fn a_piece_being_tried_is_off_until_someone_turns_it_on() {
        let registry = PieceRegistry::default();
        registry.insert(RegisteredPiece {
            title: "Symbols",
            description: "",
            stage: PieceStage::Trying,
            transform: Arc::new(Piece("symbols", Behavior::Nothing)),
        });
        assert!(registry.enabled(|_| None).is_empty());
        assert_eq!(registry.enabled(|_| Some(true)).len(), 1);
    }
}
