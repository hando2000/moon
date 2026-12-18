use std::{
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Instant,
};

use agent_spi::AgentProfileId;
use anyhow::Result;
use gpui::{App, Context, Entity, EventEmitter, SharedString, Task};
use moon_kernel::ForegroundServiceKey;
use project::ProjectPath;
use text::{Anchor, Point};

pub mod baseline;
#[cfg(any(test, feature = "test-support"))]
pub mod contract_tests;
pub mod disk_backend;
#[cfg(test)]
mod disk_backend_tests;
pub mod in_memory;
#[cfg(test)]
mod in_memory_tests;
pub mod layers;
pub mod ledger;
#[cfg(test)]
mod ledger_tests;
pub mod review;
#[cfg(test)]
mod review_tests;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SessionKey {
    pub session_id: SharedString,
    pub provider: AgentProfileId,
    pub label: SharedString,
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct HunkId(pub u64);
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DecisionId(pub u64);
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TurnId(pub u64);
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ReviewEpoch(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BaselineSource {
    PreWrite,
    MoonWrite,
    Shadow,
    GitIndex,
    Unavailable,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HunkStatus {
    Pending,
    Accepted,
    Rejected,
    Conflicted { by: ConflictSource },
    Stale,
    Applying,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConflictSource {
    Human,
    Session(SessionKey),
    External,
}
#[derive(Clone, Debug)]
pub struct AgentHunk {
    pub id: HunkId,
    pub session: SessionKey,
    pub path: ProjectPath,
    pub status: HunkStatus,
    pub baseline_range: Range<Point>,
    pub current_range: Range<Anchor>,
    pub additions: u32,
    pub deletions: u32,
    pub baseline_source: BaselineSource,
    pub partial: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HunkText {
    pub before: String,
    pub after: String,
}
#[derive(Clone, Debug)]
pub enum HunkFilter {
    Session(SessionKey),
    Path(ProjectPath),
    Project,
    PendingOnly,
}
#[derive(Clone, Copy, Debug)]
pub enum TurnEnd {
    Done,
    Interrupted,
    Crashed { exit_code: Option<i32> },
}
#[derive(Clone, Copy, Debug)]
pub enum Resolution {
    KeepMine,
    TakeAgent,
    RestoreBaseline,
}
#[derive(Clone, Debug)]
pub enum ChangeEvent {
    HunksChanged {
        paths: Vec<ProjectPath>,
    },
    WriteObserved {
        path: ProjectPath,
        session: SessionKey,
        at: Instant,
    },
    DecisionApplied {
        id: DecisionId,
    },
    SessionSummary {
        session: SessionKey,
        pending: usize,
        files: usize,
    },
    /// The review state of a file could not be saved, so a restart could lose it. Decisions on
    /// the file are refused until a save works again.
    SaveFailed {
        path: ProjectPath,
        error: SharedString,
    },
    /// A copy Moon kept of a file a decision displaced needs the person's attention. Moon never
    /// removes such a copy by itself.
    KeptFileNeedsAttention {
        /// The file the copy was displaced from; `None` for a copy Moon never recorded.
        path: Option<ProjectPath>,
        kept_path: PathBuf,
        issue: KeptFileIssue,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeptFileIssue {
    /// Something wrote to the file through a descriptor opened before the decision, after Moon
    /// read it; that text is only in the kept copy.
    WrittenAfterDecision,
    /// The copy was kept, but its directory could not be synced, so it may not survive a power
    /// loss.
    NotSynced(SharedString),
    /// The copy could not be recorded in the ledger, so a restart does not know where it is.
    NotRecorded(SharedString),
    /// The copy expired, but moving it to the trash failed; it stays where it is.
    TrashFailed(SharedString),
}

pub trait ChangeTrackerBackend: 'static {
    fn begin_turn(
        &self,
        session: SessionKey,
        worktrees: &[Arc<Path>],
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<TurnId>>;
    fn capture_baseline(
        &self,
        session: &SessionKey,
        path: &Path,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<BaselineSource>>;
    fn record_agent_write(
        &self,
        session: &SessionKey,
        path: &Path,
        tool_use_id: Option<&str>,
        cx: &mut Context<AgentChangeTracker>,
    );
    fn end_turn(&self, turn: TurnId, end: TurnEnd, cx: &mut Context<AgentChangeTracker>);
    fn hunks(&self, filter: HunkFilter, cx: &App) -> Vec<AgentHunk>;
    /// Returns exact before/after text for one hunk, or `None` when the backend cannot provide it.
    fn hunk_text(&self, _id: HunkId, _cx: &App) -> Option<HunkText> {
        None
    }
    fn open_review_epoch(
        &self,
        session: SessionKey,
        cx: &mut Context<AgentChangeTracker>,
    ) -> ReviewEpoch;
    fn inline_epoch(
        &self,
        session: &SessionKey,
        cx: &mut Context<AgentChangeTracker>,
    ) -> ReviewEpoch;
    fn accept(
        &self,
        epoch: ReviewEpoch,
        ids: &[HunkId],
        cx: &mut Context<AgentChangeTracker>,
    ) -> Result<DecisionId>;
    fn reject(
        &self,
        epoch: ReviewEpoch,
        ids: &[HunkId],
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>>;
    fn resolve(
        &self,
        epoch: ReviewEpoch,
        id: HunkId,
        how: Resolution,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>>;
    fn undo(&self, id: DecisionId, cx: &mut Context<AgentChangeTracker>) -> Task<Result<()>>;
    fn undo_last(
        &self,
        epoch: ReviewEpoch,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<Option<DecisionId>>>;
}

pub struct AgentChangeTracker(Rc<dyn ChangeTrackerBackend>);
impl AgentChangeTracker {
    pub fn new(backend: Rc<dyn ChangeTrackerBackend>) -> Self {
        Self(backend)
    }
    pub fn begin_turn(
        &mut self,
        session: SessionKey,
        worktrees: &[Arc<Path>],
        cx: &mut Context<Self>,
    ) -> Task<Result<TurnId>> {
        self.0.begin_turn(session, worktrees, cx)
    }
    pub fn capture_baseline(
        &mut self,
        session: &SessionKey,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<BaselineSource>> {
        self.0.capture_baseline(session, path, cx)
    }
    pub fn record_agent_write(
        &mut self,
        session: &SessionKey,
        path: &Path,
        tool_use_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.0.record_agent_write(session, path, tool_use_id, cx)
    }
    pub fn end_turn(&mut self, turn: TurnId, end: TurnEnd, cx: &mut Context<Self>) {
        self.0.end_turn(turn, end, cx)
    }
    pub fn hunks(&self, filter: HunkFilter, cx: &App) -> Vec<AgentHunk> {
        self.0.hunks(filter, cx)
    }
    pub fn hunk_text(&self, id: HunkId, cx: &App) -> Option<HunkText> {
        self.0.hunk_text(id, cx)
    }
    pub fn pending_count(&self, filter: HunkFilter, cx: &App) -> usize {
        self.hunks(filter, cx)
            .iter()
            .filter(|hunk| matches!(hunk.status, HunkStatus::Pending))
            .count()
    }
    pub fn open_review_epoch(
        &mut self,
        session: SessionKey,
        cx: &mut Context<Self>,
    ) -> ReviewEpoch {
        self.0.open_review_epoch(session, cx)
    }
    pub fn inline_epoch(&mut self, session: &SessionKey, cx: &mut Context<Self>) -> ReviewEpoch {
        self.0.inline_epoch(session, cx)
    }
    pub fn accept(
        &mut self,
        epoch: ReviewEpoch,
        ids: &[HunkId],
        cx: &mut Context<Self>,
    ) -> Result<DecisionId> {
        self.0.accept(epoch, ids, cx)
    }
    pub fn reject(
        &mut self,
        epoch: ReviewEpoch,
        ids: &[HunkId],
        cx: &mut Context<Self>,
    ) -> Task<Result<DecisionId>> {
        self.0.reject(epoch, ids, cx)
    }
    pub fn resolve(
        &mut self,
        epoch: ReviewEpoch,
        id: HunkId,
        how: Resolution,
        cx: &mut Context<Self>,
    ) -> Task<Result<DecisionId>> {
        self.0.resolve(epoch, id, how, cx)
    }
    pub fn undo(&mut self, id: DecisionId, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.0.undo(id, cx)
    }
    pub fn undo_last(
        &mut self,
        epoch: ReviewEpoch,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<DecisionId>>> {
        self.0.undo_last(epoch, cx)
    }
}
#[derive(Clone, Debug)]
pub struct AgentWriteLocation {
    pub path: ProjectPath,
    pub session: SessionKey,
    pub row: u32,
    pub at: std::time::Instant,
}

impl EventEmitter<AgentWriteLocation> for AgentChangeTracker {}
impl EventEmitter<ChangeEvent> for AgentChangeTracker {}
pub const AGENT_CHANGES_SERVICE: ForegroundServiceKey<AgentChangeTracker> =
    ForegroundServiceKey::new("moon.agent.changes");
pub fn agent_changes(cx: &App) -> Option<Entity<AgentChangeTracker>> {
    moon_kernel::PluginRegistry::try_global(cx)
        .and_then(|kernel| kernel.try_foreground(&AGENT_CHANGES_SERVICE))
}
