use std::{
    hash::{Hash, Hasher},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Instant,
};

use agent_spi::{AgentProfileId, TurnRecord};
use anyhow::Result;
use gpui::{App, Context, Entity, EventEmitter, SharedString, Task};
use moon_kernel::ForegroundServiceKey;
use project::ProjectPath;
use text::{Anchor, Point};

pub mod baseline;
mod checkpoints;
#[cfg(test)]
mod checkpoints_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod contract_tests;
mod conversation;
pub mod disk_backend;
#[cfg(test)]
mod disk_backend_tests;
mod history;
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

pub use checkpoints::{
    CHECKPOINT_RETENTION_SECONDS, KeptInRewind, KeptReason, NOTE_LENGTH_LIMIT, NewNote,
    NotCapturedReason, NoteId, NoteKind, OverlayNote, PieceStats, RewindAction, RewindFailed,
    RewindFile, RewindOutcome, RewindPlan, StoredTurnRecord, TOOL_EVENT_RETENTION_SECONDS,
    TurnPrompt, TurnSummary, content_hash,
};
pub use conversation::{
    CheckRun, RejectReason, SESSION_CONVERSATIONS, SessionConversations,
    SessionConversationsBackend, TurnAccount, session_conversations,
};
pub use history::{
    CompiledRule, DecidedChange, ReviewRule, RuleDraft, RuleId, RuleKind, RuleReplay, Verdict,
};

#[derive(Clone, Debug)]
pub struct SessionKey {
    pub session_id: SharedString,
    pub provider: AgentProfileId,
    /// What people see. A chat's name can change, so it doesn't tell sessions apart.
    pub label: SharedString,
}

impl PartialEq for SessionKey {
    fn eq(&self, other: &Self) -> bool {
        self.session_id == other.session_id && self.provider == other.provider
    }
}

impl Eq for SessionKey {}

impl Hash for SessionKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.session_id.hash(state);
        self.provider.hash(state);
    }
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
/// What a file would hold without some of its changes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileWithout {
    pub abs_path: PathBuf,
    /// `None` when the file would not exist.
    pub text: Option<String>,
}
/// The files a turn changed, as they were when it began.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TurnStart {
    pub files: Vec<FileWithout>,
    /// Files the turn changed whose earlier text Moon does not have.
    pub unknown: Vec<PathBuf>,
}
#[derive(Clone, Debug)]
pub enum HunkFilter {
    Session(SessionKey),
    Path(ProjectPath),
    Project,
    PendingOnly,
    /// The turn's session's hunks in the files that turn changed. A hunk can also hold lines
    /// from the session's other turns.
    Turn(TurnId),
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
    /// A turn of the session began or ended, or more is known about one.
    TurnsChanged {
        session: SessionKey,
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
    /// The affected files as they would be if `ids` were rejected together. Writes nothing.
    fn without(&self, _ids: &[HunkId]) -> Result<Vec<FileWithout>> {
        anyhow::bail!("this change tracker cannot leave changes out")
    }
    /// Pending changes of the other sessions whose agents are working right now, which are likely
    /// to be half done.
    fn unfinished_elsewhere(&self, _session: &SessionKey, _cx: &App) -> Vec<AgentHunk> {
        Vec::new()
    }
    fn turn_start(&self, _turn: TurnId, _cx: &App) -> Task<Result<TurnStart>> {
        no_checkpoints()
    }
    /// Keep why the person rejected a change with the decision, in the history on this computer.
    fn explain_reject(
        &self,
        _decision: DecisionId,
        _hunk: HunkId,
        _reason: String,
        _cx: &App,
    ) -> Task<Result<()>> {
        no_checkpoints()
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

    /// A person saved their own changes to a file, which now holds `content`.
    fn note_person_saved(
        &self,
        _path: &Path,
        _content: String,
        _cx: &mut Context<AgentChangeTracker>,
    ) {
    }

    /// Why rewinding, turn records and notes do not work, or `None` when they do.
    fn checkpoints_unavailable(&self, _cx: &App) -> Option<SharedString> {
        Some(NO_CHECKPOINTS.into())
    }
    /// The store behind the tracker, for reading notes and records away from the main thread.
    fn ledger(&self) -> Option<Arc<ledger::Ledger>> {
        None
    }
    fn rewind_plan(
        &self,
        _session: &SessionKey,
        _to_before_turn_no: u32,
        _cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<RewindPlan>> {
        no_checkpoints()
    }
    fn rewind(
        &self,
        _plan: RewindPlan,
        _cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<RewindOutcome>> {
        no_checkpoints()
    }
    fn record_turn(
        &self,
        _turn: TurnId,
        _record: TurnRecord,
        _cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<()>> {
        no_checkpoints()
    }
    fn describe_turn(
        &self,
        _turn: TurnId,
        _prompt: TurnPrompt,
        _cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<()>> {
        no_checkpoints()
    }
    fn turn_records(
        &self,
        _session: &SessionKey,
        _cx: &App,
    ) -> Task<Result<Vec<StoredTurnRecord>>> {
        no_checkpoints()
    }
    fn turns(&self, _session: &SessionKey, _cx: &App) -> Task<Result<Vec<TurnSummary>>> {
        no_checkpoints()
    }
    fn piece_stats(&self, _model: Option<String>, _cx: &App) -> Task<Result<Vec<PieceStats>>> {
        no_checkpoints()
    }
    fn add_note(&self, _note: NewNote, _cx: &App) -> Task<Result<NoteId>> {
        no_checkpoints()
    }
    fn notes_for_symbol(
        &self,
        _project_root: &Path,
        _abs_path: &Path,
        _symbol_path: &str,
        _current_text: &str,
        _cx: &App,
    ) -> Task<Result<Vec<OverlayNote>>> {
        no_checkpoints()
    }
    fn notes_for_project(&self, _project_root: &Path, _cx: &App) -> Task<Result<Vec<OverlayNote>>> {
        no_checkpoints()
    }
    fn forget_note(&self, _id: NoteId, _cx: &App) -> Task<Result<()>> {
        no_checkpoints()
    }
}

const NO_CHECKPOINTS: &str = "this change tracker keeps no checkpoints";

fn no_checkpoints<T: 'static>() -> Task<Result<T>> {
    Task::ready(Err(anyhow::anyhow!(NO_CHECKPOINTS)))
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
    pub fn note_person_saved(&mut self, path: &Path, content: String, cx: &mut Context<Self>) {
        self.0.note_person_saved(path, content, cx)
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
    pub fn without(&self, ids: &[HunkId]) -> Result<Vec<FileWithout>> {
        self.0.without(ids)
    }
    pub fn unfinished_elsewhere(&self, session: &SessionKey, cx: &App) -> Vec<AgentHunk> {
        self.0.unfinished_elsewhere(session, cx)
    }
    pub fn turn_start(&self, turn: TurnId, cx: &App) -> Task<Result<TurnStart>> {
        self.0.turn_start(turn, cx)
    }
    pub fn explain_reject(
        &self,
        decision: DecisionId,
        hunk: HunkId,
        reason: String,
        cx: &App,
    ) -> Task<Result<()>> {
        self.0.explain_reject(decision, hunk, reason, cx)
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
    pub fn checkpoints_unavailable(&self, cx: &App) -> Option<SharedString> {
        self.0.checkpoints_unavailable(cx)
    }
    pub fn ledger(&self) -> Option<Arc<ledger::Ledger>> {
        self.0.ledger()
    }
    /// Work out what undoing the file changes of `to_before_turn_no` and every later turn of the
    /// session would do. Fails while the session has a turn running.
    pub fn rewind_plan(
        &mut self,
        session: &SessionKey,
        to_before_turn_no: u32,
        cx: &mut Context<Self>,
    ) -> Task<Result<RewindPlan>> {
        self.0.rewind_plan(session, to_before_turn_no, cx)
    }
    /// Apply a plan to every file in its `restore` list, or to none. Fails with [`RewindFailed`]
    /// when a file no longer matches the plan or cannot be written.
    pub fn rewind(
        &mut self,
        plan: RewindPlan,
        cx: &mut Context<Self>,
    ) -> Task<Result<RewindOutcome>> {
        self.0.rewind(plan, cx)
    }
    pub fn record_turn(
        &mut self,
        turn: TurnId,
        record: TurnRecord,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.0.record_turn(turn, record, cx)
    }
    /// Remember what the person asked for in a turn, and where in the chat they asked.
    pub fn describe_turn(
        &mut self,
        turn: TurnId,
        prompt: TurnPrompt,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.0.describe_turn(turn, prompt, cx)
    }
    pub fn turn_records(
        &self,
        session: &SessionKey,
        cx: &App,
    ) -> Task<Result<Vec<StoredTurnRecord>>> {
        self.0.turn_records(session, cx)
    }
    pub fn turns(&self, session: &SessionKey, cx: &App) -> Task<Result<Vec<TurnSummary>>> {
        self.0.turns(session, cx)
    }
    /// Statistics for one model, or for every model when `model` is `None`.
    pub fn piece_stats(&self, model: Option<String>, cx: &App) -> Task<Result<Vec<PieceStats>>> {
        self.0.piece_stats(model, cx)
    }
    pub fn add_note(&self, note: NewNote, cx: &App) -> Task<Result<NoteId>> {
        self.0.add_note(note, cx)
    }
    /// For the person: stale notes are included and marked. For a model, read
    /// [`ledger::Ledger::notes_for_model`] through [`AgentChangeTracker::ledger`].
    pub fn notes_for_symbol(
        &self,
        project_root: &Path,
        abs_path: &Path,
        symbol_path: &str,
        current_text: &str,
        cx: &App,
    ) -> Task<Result<Vec<OverlayNote>>> {
        self.0
            .notes_for_symbol(project_root, abs_path, symbol_path, current_text, cx)
    }
    pub fn notes_for_project(
        &self,
        project_root: &Path,
        cx: &App,
    ) -> Task<Result<Vec<OverlayNote>>> {
        self.0.notes_for_project(project_root, cx)
    }
    pub fn forget_note(&self, id: NoteId, cx: &App) -> Task<Result<()>> {
        self.0.forget_note(id, cx)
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
