//! Every git command Studio runs (ADR-29).
//!
//! Uses the git binary that ships with Moon, `--no-optional-locks` for reads, and
//! `core.hooksPath=/dev/null` for everything except `CommitHooks::Run`.
//!
//! These commands run outside the sandbox on a folder that an agent has written to, so the folder
//! must not be able to choose what git executes (ADR-29):
//! - Every command on a worktree gets `--git-dir=<repository>/.git/worktrees/<name>` and
//!   `--work-tree`. The `.git` file inside the worktree is never trusted.
//! - `SAFE_CONFIG` goes on every command line.
//! - After an agent run, `nested_repositories` comes first. While it finds something, no other git
//!   command touches the worktree.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use studio_core::{
    machine::{MergeResult, UpdateResult},
    model::{MergeJournal, Millis},
};

use crate::NOT_BUILT;

pub const SAFE_CONFIG: [&str; 3] = [
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "submodule.recurse=false",
];

#[derive(Clone, Debug)]
pub struct Git {
    pub binary: PathBuf,
    /// Root of the person's checkout.
    pub repository: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryFacts {
    pub root: PathBuf,
    pub has_commit: bool,
    /// A merge, rebase or cherry-pick is in progress (`FR-SETUP-02.AC3`).
    pub busy: bool,
    pub has_submodules: bool,
    pub uses_lfs: bool,
    pub current_branch: Option<String>,
    pub base_guess: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffFile {
    pub path: PathBuf,
    /// `None` for a binary file.
    pub lines: Option<(usize, usize)>,
    pub is_new: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitHooks {
    /// Runs `pre-commit` and `commit-msg` confined to the worktree (`E-24`).
    Run,
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Committed {
    NothingToCommit,
    Commit(String),
    HookRefused { output_tail: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Concluded {
    /// The merge had finished. Record it as merged.
    Merged,
    /// Git was cut off. The checkout is back on the old base and the merge may be tried again.
    PutBack,
    /// The person changed these files after the interruption. Nothing was touched.
    PersonChanged { files: Vec<PathBuf> },
}

impl Git {
    /// `Ok(None)` when `directory` is not inside a repository (`E-08`).
    pub async fn facts(&self, _directory: &Path) -> Result<Option<RepositoryFacts>> {
        bail!(NOT_BUILT)
    }
    pub async fn create_worktree(&self, _path: &Path, _branch: &str, _base: &str) -> Result<()> {
        bail!(NOT_BUILT)
    }
    /// The branch exists and the directory is gone (`E-17`).
    pub async fn rebuild_worktree(&self, _path: &Path, _branch: &str) -> Result<()> {
        bail!(NOT_BUILT)
    }
    /// Removes the directory and its registration. Not an error when it is already gone.
    pub async fn remove_worktree(&self, _path: &Path) -> Result<()> {
        bail!(NOT_BUILT)
    }
    /// Every `.git` (any case) below the root of `worktree` that the base commit does not explain:
    /// a repository made inside the thread, or a submodule whose `.git` file no longer says what it
    /// said. Walks the disk and runs no git command. Skips folders that git ignores.
    pub async fn nested_repositories(&self, _worktree: &Path) -> Result<Vec<PathBuf>> {
        bail!(NOT_BUILT)
    }
    /// Changes in `worktree` since `since`, committed or not, untracked files included.
    pub async fn diff(&self, _worktree: &Path, _since: &str) -> Result<Vec<DiffFile>> {
        bail!(NOT_BUILT)
    }
    /// Puts paths back to `HEAD`; deletes the ones `HEAD` does not have.
    pub async fn put_back(&self, _worktree: &Path, _paths: &[PathBuf]) -> Result<()> {
        bail!(NOT_BUILT)
    }
    pub async fn commit(
        &self,
        _worktree: &Path,
        _message: &str,
        _hooks: CommitHooks,
    ) -> Result<Committed> {
        bail!(NOT_BUILT)
    }
    pub async fn tip(&self, _reference: &str) -> Result<Option<String>> {
        bail!(NOT_BUILT)
    }
    pub async fn contains(&self, _commit: &str, _ancestor: &str) -> Result<bool> {
        bail!(NOT_BUILT)
    }
    /// On `Conflict` the worktree is untouched.
    pub async fn update_from_base(&self, _worktree: &Path, _base: &str) -> Result<UpdateResult> {
        bail!(NOT_BUILT)
    }
    /// Starts the conflicted merge on purpose so that Build can solve it. `commit` ends it.
    pub async fn open_conflict(&self, _worktree: &Path, _base: &str) -> Result<Vec<PathBuf>> {
        bail!(NOT_BUILT)
    }
    /// Creates the merge commit. Changes no branch and no file.
    pub async fn prepare_merge(
        &self,
        _base_branch: &str,
        _base: &str,
        _tip: &str,
        _message: &str,
    ) -> Result<MergeJournal> {
        bail!(NOT_BUILT)
    }
    /// The journal must already be on disk. `unsaved` are open buffers and unreviewed Orbit changes.
    pub async fn apply_merge(
        &self,
        _journal: &MergeJournal,
        _unsaved: &[PathBuf],
    ) -> Result<MergeResult> {
        bail!(NOT_BUILT)
    }
    pub async fn conclude_merge(&self, _journal: &MergeJournal) -> Result<Concluded> {
        bail!(NOT_BUILT)
    }
    /// Moves the branch tip to `refs/moon-studio/deleted/` and deletes the branch.
    pub async fn put_branch_aside(&self, _branch: &str, _number: i64, _at: Millis) -> Result<()> {
        bail!(NOT_BUILT)
    }
    pub async fn drop_branches_put_aside_before(&self, _at: Millis) -> Result<()> {
        bail!(NOT_BUILT)
    }
}
