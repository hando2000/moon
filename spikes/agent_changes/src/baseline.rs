use crate::model::FileReview;
use crate::transcript::TranscriptEvent;
use anyhow::{Result, anyhow, bail};
use std::collections::{BTreeMap, BTreeSet};

/// Where a file's B came from, in the order 02a §1.4 tries them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaselineSource {
    /// L1: read at the CLI's permission request, before it wrote.
    PreWrite,
    /// L3: copied at turn start because the file was dirty or untracked.
    Shadow,
    /// L4: the file was clean, so B is its git index blob (empty when the file did not exist).
    GitIndex,
    /// L5: nothing recorded B. Reject is disabled for this file.
    Unavailable,
}

/// The files Moon sees. `git_index` is `None` outside a git repository.
#[derive(Clone, Debug, Default)]
pub struct Workspace {
    pub disk: BTreeMap<String, String>,
    pub git_index: Option<BTreeMap<String, String>>,
}

impl Workspace {
    fn is_dirty(&self, path: &str) -> bool {
        match &self.git_index {
            Some(index) => index.get(path) != self.disk.get(path),
            None => true,
        }
    }
}

pub struct TrackedFile {
    pub source: BaselineSource,
    pub review: FileReview,
}

/// One agent session's turn over a workspace: the L1/L3/L4/L5 capture order of 02a §1.4, played
/// against transcript events instead of a live CLI.
pub struct Turn {
    shadow: BTreeMap<String, String>,
    /// Dirty or untracked files too large to shadow. Their B is unknown, so they must never fall
    /// back to the git index (review G02-1, item 3).
    unshadowed: BTreeSet<String>,
    shadow_limit: usize,
    files: BTreeMap<String, TrackedFile>,
    git_index: Option<BTreeMap<String, String>>,
}

impl Turn {
    /// `begin_turn`: shadow every dirty or untracked file no larger than `shadow_limit` bytes.
    pub fn begin(workspace: &Workspace, shadow_limit: usize) -> Self {
        let mut shadow = BTreeMap::new();
        let mut unshadowed = BTreeSet::new();
        for (path, content) in &workspace.disk {
            if !workspace.is_dirty(path) {
                continue;
            }
            if content.len() <= shadow_limit {
                shadow.insert(path.clone(), content.clone());
            } else {
                unshadowed.insert(path.clone());
            }
        }
        Self {
            shadow,
            unshadowed,
            shadow_limit,
            files: BTreeMap::new(),
            git_index: workspace.git_index.clone(),
        }
    }

    pub fn file(&self, path: &str) -> Option<&TrackedFile> {
        self.files.get(path)
    }

    pub fn files(&self) -> impl Iterator<Item = (&String, &TrackedFile)> {
        self.files.iter()
    }

    pub fn apply(&mut self, event: &TranscriptEvent, workspace: &mut Workspace) -> Result<()> {
        match event {
            TranscriptEvent::WriteGate { paths } => {
                for path in paths {
                    if !self.files.contains_key(path) {
                        let baseline = workspace.disk.get(path).cloned().unwrap_or_default();
                        self.track(path, BaselineSource::PreWrite, baseline);
                    }
                }
            }
            TranscriptEvent::WriteAnnounced { .. } | TranscriptEvent::TurnEnd => {}
            TranscriptEvent::Write { path, content } => {
                if !self.files.contains_key(path) {
                    let (source, baseline) = self.fallback_baseline(path);
                    self.track(path, source, baseline);
                }
                if let Some(file) = self.files.get_mut(path) {
                    file.review.agent_write(content.clone());
                }
                workspace.disk.insert(path.clone(), content.clone());
            }
            TranscriptEvent::HumanEdit { path, content } => {
                match self.files.get_mut(path) {
                    Some(file) => file.review.human_edit(content.clone()),
                    // Moon sees the person's edit before any agent touches the file, so the
                    // shadow must follow it; otherwise B would predate the edit and Reject would
                    // throw it away.
                    None if content.len() <= self.shadow_limit => {
                        self.unshadowed.remove(path);
                        self.shadow.insert(path.clone(), content.clone());
                    }
                    None => {
                        self.shadow.remove(path);
                        self.unshadowed.insert(path.clone());
                    }
                }
                workspace.disk.insert(path.clone(), content.clone());
            }
        }
        Ok(())
    }

    /// Reject every pending hunk in every file and write the results back to disk.
    pub fn reject_all(&mut self, workspace: &mut Workspace) -> Result<()> {
        for (path, file) in &mut self.files {
            if file.source == BaselineSource::Unavailable {
                bail!("{path} has no baseline; Reject is disabled");
            }
            while !file.review.hunks().is_empty() {
                file.review
                    .reject(0)
                    .map_err(|error| anyhow!("{path}: {error}"))?;
            }
            workspace
                .disk
                .insert(path.clone(), file.review.current().to_owned());
        }
        Ok(())
    }

    /// The write arrived without a gate (seen afterwards, like a file watcher would), so B comes
    /// from the turn-start shadow or the git index.
    fn fallback_baseline(&self, path: &str) -> (BaselineSource, String) {
        if let Some(content) = self.shadow.get(path) {
            return (BaselineSource::Shadow, content.clone());
        }
        if self.unshadowed.contains(path) {
            return (BaselineSource::Unavailable, String::new());
        }
        match &self.git_index {
            Some(index) => (
                BaselineSource::GitIndex,
                index.get(path).cloned().unwrap_or_default(),
            ),
            None => (BaselineSource::Unavailable, String::new()),
        }
    }

    fn track(&mut self, path: &str, source: BaselineSource, baseline: String) {
        self.files.insert(
            path.to_owned(),
            TrackedFile {
                source,
                review: FileReview::new(baseline),
            },
        );
    }
}
