use crate::model::{FileReview, HunkStatus};
use anyhow::{Result, anyhow};

/// Several agent sessions writing the same file (02a §1.5). Each session keeps its own
/// `FileReview` whose B is the text right before that session's first write, so it already holds
/// the earlier sessions' pending changes. A change made by anyone else (a person, another
/// session, a decision on another layer) reaches a layer as an outside edit: folded into its B and
/// A when it does not touch that layer's hunks, `Conflicted` when it does.
#[derive(Default)]
pub struct FileLayers {
    layers: Vec<(String, FileReview)>,
    current: String,
}

impl FileLayers {
    pub fn new(current: impl Into<String>) -> Self {
        Self {
            layers: Vec::new(),
            current: current.into(),
        }
    }

    pub fn current(&self) -> &str {
        &self.current
    }

    pub fn review(&self, session: &str) -> Option<&FileReview> {
        self.layers
            .iter()
            .find(|(name, _)| name == session)
            .map(|(_, review)| review)
    }

    pub fn statuses(&self, session: &str) -> Vec<HunkStatus> {
        self.review(session)
            .map(|review| review.hunks().iter().map(|hunk| hunk.status).collect())
            .unwrap_or_default()
    }

    pub fn agent_write(&mut self, session: &str, content: impl Into<String>) {
        let content = content.into();
        if self.review(session).is_none() {
            self.layers
                .push((session.to_owned(), FileReview::new(self.current.clone())));
        }
        for (name, review) in &mut self.layers {
            if name == session {
                review.agent_write(content.clone());
            } else {
                review.session_edit(content.clone());
            }
        }
        self.current = content;
    }

    pub fn human_edit(&mut self, content: impl Into<String>) {
        let content = content.into();
        for (_, review) in &mut self.layers {
            review.human_edit(content.clone());
        }
        self.current = content;
    }

    pub fn accept(&mut self, session: &str, index: usize) -> Result<()> {
        // Accept moves only this layer's B; C does not change, so other layers see nothing.
        self.layer_mut(session)?.accept(index)
    }

    pub fn reject(&mut self, session: &str, index: usize) -> Result<()> {
        let layer = self.layer_mut(session)?;
        layer.reject(index)?;
        let content = layer.current().to_owned();
        self.propagate(session, content);
        Ok(())
    }

    /// Drop the bottom layers that have nothing left to review, so the next layer's B becomes the
    /// file's original baseline.
    pub fn collapse_reviewed(&mut self) {
        while self
            .layers
            .first()
            .is_some_and(|(_, review)| review.hunks().is_empty())
        {
            self.layers.remove(0);
        }
    }

    pub fn sessions(&self) -> Vec<&str> {
        self.layers.iter().map(|(name, _)| name.as_str()).collect()
    }

    fn layer_mut(&mut self, session: &str) -> Result<&mut FileReview> {
        self.layers
            .iter_mut()
            .find(|(name, _)| name == session)
            .map(|(_, review)| review)
            .ok_or_else(|| anyhow!("{session} never wrote this file"))
    }

    fn propagate(&mut self, from: &str, content: String) {
        for (name, review) in &mut self.layers {
            if name != from {
                review.session_edit(content.clone());
            }
        }
        self.current = content;
    }
}
