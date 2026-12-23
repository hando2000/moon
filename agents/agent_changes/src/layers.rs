use anyhow::{Result, anyhow, ensure};

use crate::Resolution;
use crate::review::{FileReview, LayerId, Origin, ReviewHunk};

/// Every agent session that wrote one file, in the order they first wrote it (02a §1.5,
/// UC-06 A2). Each layer's B is the text right before that session's first write, so it already
/// holds the pending changes of the layers below. A change made by anyone else (a person, another
/// session, a decision on another layer, a write outside Moon) reaches a layer as an outside edit:
/// folded into its B and A when it does not touch that layer's hunks, `Conflicted` when it does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileLayers {
    layers: Vec<Layer>,
    current: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Layer {
    pub id: LayerId,
    pub review: FileReview,
}

/// What a decision on one file changed, kept so it can be undone. Undo only runs while the file
/// is exactly as the decision left it, so it never rolls back over a later edit (I4, BR-17).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileDecision {
    pub before: FileLayers,
    pub after: FileLayers,
}

impl FileLayers {
    pub fn new(current: impl Into<String>) -> Self {
        Self {
            layers: Vec::new(),
            current: current.into(),
        }
    }

    /// Rebuild saved layers. Every layer's C must be the file's current text.
    pub fn restore(current: String, layers: Vec<Layer>) -> Result<Self> {
        for layer in &layers {
            ensure!(
                layer.review.current() == current,
                "layer {:?} does not match the file",
                layer.id
            );
        }
        Ok(Self { layers, current })
    }

    pub fn current(&self) -> &str {
        &self.current
    }

    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    pub fn review(&self, layer: LayerId) -> Option<&FileReview> {
        self.layers
            .iter()
            .find(|entry| entry.id == layer)
            .map(|entry| &entry.review)
    }

    pub fn hunks(&self, layer: LayerId) -> Vec<ReviewHunk> {
        self.review(layer)
            .map(FileReview::hunks)
            .unwrap_or_default()
    }

    pub fn agent_write(&mut self, layer: LayerId, content: impl Into<String>) {
        let content = content.into();
        if self.review(layer).is_none() {
            self.layers.push(Layer {
                id: layer,
                review: FileReview::new(self.current.clone()),
            });
        }
        for entry in &mut self.layers {
            if entry.id == layer {
                entry.review.agent_write(content.clone());
            } else {
                entry
                    .review
                    .outside_edit(content.clone(), Origin::OtherSession(layer));
            }
        }
        self.current = content;
    }

    /// Add a layer for a session whose baseline was captured but whose write was never recorded
    /// (Moon stopped in between). If the file no longer matches B, the difference shows as a
    /// conflicted hunk of this layer rather than being folded into its baseline.
    pub fn recover_layer(&mut self, layer: LayerId, baseline: impl Into<String>) -> Result<()> {
        ensure!(
            self.review(layer).is_none(),
            "layer {layer:?} already exists"
        );
        let mut review = FileReview::new(baseline);
        if review.current() != self.current {
            review.unexplained_change(self.current.clone());
        }
        self.layers.push(Layer { id: layer, review });
        Ok(())
    }

    /// Add a layer for a session whose first write a person saved over before Moon knew of it.
    /// `saved` is what they saved.
    pub fn add_layer_under_person(
        &mut self,
        layer: LayerId,
        baseline: impl Into<String>,
        saved: impl Into<String>,
    ) {
        let saved = saved.into();
        if self.current != saved {
            self.external_edit(saved.clone());
        }
        let mut review = FileReview::new(baseline);
        review.change_shared_with_person(saved);
        self.layers.push(Layer { id: layer, review });
    }

    pub fn human_edit(&mut self, content: impl Into<String>) {
        self.outside_edit(content.into(), Origin::Human);
    }

    /// The file changed on disk without Moon writing it.
    pub fn external_edit(&mut self, content: impl Into<String>) {
        self.outside_edit(content.into(), Origin::External);
    }

    pub fn accept(&mut self, layer: LayerId, indices: &[usize]) -> Result<FileDecision> {
        // Accept only moves this layer's B. C does not change, so other layers see nothing.
        self.decide(layer, |review| review.accept(indices))
    }

    pub fn reject(&mut self, layer: LayerId, indices: &[usize]) -> Result<FileDecision> {
        self.decide(layer, |review| review.reject(indices))
    }

    pub fn resolve(
        &mut self,
        layer: LayerId,
        index: usize,
        how: Resolution,
    ) -> Result<FileDecision> {
        self.decide(layer, |review| review.resolve(index, how))
    }

    /// Take the file back to text it held earlier. `layer` is the session being rewound, if it
    /// reviews this file; to every other layer this is an outside edit. With `nothing_earlier`
    /// the text is from before that session's first change, so its review starts over.
    pub fn rewind(
        &mut self,
        layer: Option<LayerId>,
        content: impl Into<String>,
        nothing_earlier: bool,
    ) -> FileDecision {
        let before = self.clone();
        let content = content.into();
        for entry in &mut self.layers {
            if Some(entry.id) == layer {
                if nothing_earlier {
                    entry.review = FileReview::new(content.clone());
                } else {
                    entry.review.rewind(content.clone());
                }
            } else {
                let origin = layer.map_or(Origin::External, Origin::OtherSession);
                entry.review.outside_edit(content.clone(), origin);
            }
        }
        self.current = content;
        FileDecision {
            before,
            after: self.clone(),
        }
    }

    pub fn undo(&mut self, decision: &FileDecision) -> Result<()> {
        ensure!(
            *self == decision.after,
            "the file changed after the decision; undo would discard those changes"
        );
        *self = decision.before.clone();
        Ok(())
    }

    /// Drop bottom layers that have nothing left to review, so the next layer's B becomes the
    /// file's original baseline. Call this when a review closes, not after each decision: it
    /// changes the layers, which blocks undo of earlier decisions.
    pub fn collapse_reviewed(&mut self) -> Vec<LayerId> {
        let mut removed = Vec::new();
        while let Some(first) = self.layers.first()
            && first.review.hunks().is_empty()
        {
            removed.push(first.id);
            self.layers.remove(0);
        }
        removed
    }

    /// Drop layers that have nothing left to review. Undoing an earlier decision on them is not
    /// possible afterwards.
    pub fn remove_reviewed(&mut self, ids: &[LayerId]) {
        self.layers
            .retain(|layer| !ids.contains(&layer.id) || !layer.review.hunks().is_empty());
    }

    fn outside_edit(&mut self, content: String, origin: Origin) {
        for entry in &mut self.layers {
            entry.review.outside_edit(content.clone(), origin);
        }
        self.current = content;
    }

    fn decide(
        &mut self,
        layer: LayerId,
        apply: impl FnOnce(&mut FileReview) -> Result<()>,
    ) -> Result<FileDecision> {
        let before = self.clone();
        let review = self
            .layers
            .iter_mut()
            .find(|entry| entry.id == layer)
            .map(|entry| &mut entry.review)
            .ok_or_else(|| anyhow!("layer {layer:?} never wrote this file"))?;
        apply(review)?;
        let content = review.current().to_owned();
        if content != self.current {
            for entry in &mut self.layers {
                if entry.id != layer {
                    entry
                        .review
                        .outside_edit(content.clone(), Origin::OtherSession(layer));
                }
            }
            self.current = content;
        }
        Ok(FileDecision {
            before,
            after: self.clone(),
        })
    }
}
