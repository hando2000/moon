use std::collections::HashMap;

use anyhow::{Result, anyhow, ensure};

use crate::{DecisionId, ReviewEpoch};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Document {
    baseline: String,
    agent: String,
    current: String,
    pending: bool,
    revision: u64,
}

#[derive(Clone, Debug)]
struct Decision {
    epoch: ReviewEpoch,
    before: Document,
    after_revision: u64,
    undone: bool,
}

/// An in-memory review model for tests; callers supply edits explicitly.
#[derive(Clone, Default)]
pub struct MemoryTracker {
    document: Document,
    epochs: u64,
    decisions: HashMap<DecisionId, Decision>,
    order: Vec<DecisionId>,
}

impl MemoryTracker {
    pub fn initialize(&mut self, baseline: &str) {
        self.document = Document {
            baseline: baseline.into(),
            agent: baseline.into(),
            current: baseline.into(),
            ..Default::default()
        };
        self.decisions.clear();
        self.order.clear();
    }
    pub fn agent_write(&mut self, text: &str) {
        self.document.agent = text.into();
        self.document.current = text.into();
        self.document.pending = self.document.baseline != text;
        self.document.revision += 1;
    }
    pub fn human_append(&mut self, text: &str) {
        self.document.current.push_str(text);
        self.document.revision += 1;
    }
    pub fn open_epoch(&mut self) -> ReviewEpoch {
        let epoch = ReviewEpoch(self.epochs);
        self.epochs += 1;
        epoch
    }
    pub fn accept_all(&mut self, epoch: ReviewEpoch) -> Result<DecisionId> {
        self.decide(epoch, true)
    }
    pub fn reject_all(&mut self, epoch: ReviewEpoch) -> Result<DecisionId> {
        self.decide(epoch, false)
    }
    fn decide(&mut self, epoch: ReviewEpoch, accept: bool) -> Result<DecisionId> {
        ensure!(epoch.0 < self.epochs, "unknown review epoch");
        ensure!(self.document.pending, "no pending changes");
        let before = self.document.clone();
        if accept {
            self.document.baseline = self.document.current.clone();
        } else {
            let suffix = self
                .document
                .current
                .strip_prefix(&self.document.agent)
                .ok_or_else(|| anyhow!("human edits conflict with agent changes"))?;
            self.document.current = format!("{}{suffix}", self.document.baseline);
        }
        self.document.pending = false;
        self.document.revision += 1;
        let id = DecisionId(self.order.len() as u64);
        self.decisions.insert(
            id,
            Decision {
                epoch,
                before,
                after_revision: self.document.revision,
                undone: false,
            },
        );
        self.order.push(id);
        Ok(id)
    }
    pub fn undo(&mut self, id: DecisionId) -> Result<()> {
        let decision = self
            .decisions
            .get_mut(&id)
            .ok_or_else(|| anyhow!("unknown decision"))?;
        ensure!(!decision.undone, "decision already undone");
        ensure!(
            decision.after_revision == self.document.revision,
            "decision conflicts with later edits"
        );
        self.document = decision.before.clone();
        decision.undone = true;
        Ok(())
    }
    pub fn undo_last(&mut self, epoch: ReviewEpoch) -> Result<Option<DecisionId>> {
        ensure!(epoch.0 < self.epochs, "unknown review epoch");
        let id = self.order.iter().rev().copied().find(|id| {
            self.decisions
                .get(id)
                .is_some_and(|decision| decision.epoch == epoch && !decision.undone)
        });
        if let Some(id) = id {
            self.undo(id)?;
        }
        Ok(id)
    }
    pub fn baseline(&self) -> &str {
        &self.document.baseline
    }
    pub fn current(&self) -> &str {
        &self.document.current
    }
    pub fn is_pending(&self) -> bool {
        self.document.pending
    }
}

#[cfg(test)]
impl crate::contract_tests::TrackerContract for MemoryTracker {
    type Epoch = ReviewEpoch;
    type Decision = DecisionId;
    type Hunks = bool;
    fn initialize(&mut self, baseline: &str) {
        self.initialize(baseline);
    }
    fn agent_write(&mut self, text: &str) {
        self.agent_write(text);
    }
    fn human_append(&mut self, text: &str) {
        self.human_append(text);
    }
    fn open_epoch(&mut self) -> ReviewEpoch {
        self.open_epoch()
    }
    fn accept_all(&mut self, epoch: ReviewEpoch) -> DecisionId {
        self.accept_all(epoch).expect("accept")
    }
    fn reject_all(&mut self, epoch: ReviewEpoch) -> DecisionId {
        self.reject_all(epoch).expect("reject")
    }
    fn undo(&mut self, decision: DecisionId) -> Result<()> {
        self.undo(decision)
    }
    fn undo_last(&mut self, epoch: ReviewEpoch) -> Result<Option<DecisionId>> {
        self.undo_last(epoch)
    }
    fn restart(&mut self) {
        let persisted = self.clone();
        *self = Self::default();
        *self = persisted;
    }
    fn baseline(&self) -> String {
        self.baseline().into()
    }
    fn current(&self) -> String {
        self.current().into()
    }
    fn hunks(&self) -> bool {
        self.is_pending()
    }
}

use crate::{
    AgentChangeTracker, AgentHunk, BaselineSource, ChangeEvent, ChangeTrackerBackend, FileWithout,
    HunkFilter, HunkId, HunkStatus, HunkText, NewNote, NoteId, OverlayNote, PieceStats, Resolution,
    RewindFailed, RewindOutcome, RewindPlan, SessionKey, StoredTurnRecord, TurnEnd, TurnId,
    TurnPrompt, TurnStart, TurnSummary,
    checkpoints::{
        Checkpoint, FileState, NotedFile, RewindInput, clean_note_text, line_changes, plan_rewind,
        summarize_pieces,
    },
    content_hash,
};
use agent_spi::{TurnOutcome, TurnRecord};
use gpui::{App, Context, Task};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
struct MemoryHunk {
    hunk: AgentHunk,
    path: PathBuf,
    document: Document,
}

#[derive(Clone)]
struct MemoryDecision {
    epoch: ReviewEpoch,
    before: Vec<MemoryHunk>,
    revisions: Vec<(HunkId, u64)>,
    /// What a rewind wrote: path, text before, text after.
    files: Vec<(PathBuf, Option<String>, Option<String>)>,
    undone: bool,
}

#[derive(Clone)]
struct MemoryTurn {
    id: TurnId,
    session: SessionKey,
    turn_no: u32,
    /// Every file when the turn began.
    start: HashMap<PathBuf, String>,
    files: BTreeMap<PathBuf, Checkpoint>,
    outcome: Option<TurnOutcome>,
    record: Option<TurnRecord>,
    prompt: Option<TurnPrompt>,
    checkpoints_lost: bool,
}

#[derive(Clone, Default)]
struct BackendState {
    hunks: HashMap<HunkId, MemoryHunk>,
    epochs: HashMap<ReviewEpoch, SessionKey>,
    inline_epochs: HashMap<SessionKey, ReviewEpoch>,
    decisions: HashMap<DecisionId, MemoryDecision>,
    decision_order: Vec<DecisionId>,
    turns: HashMap<TurnId, SessionKey>,
    files: HashMap<PathBuf, String>,
    history: Vec<MemoryTurn>,
    checkpoint_texts: HashMap<String, String>,
    notes: Vec<(PathBuf, OverlayNote, NotedFile)>,
    next_epoch: u64,
    next_turn: u64,
    next_decision: u64,
}

/// A test backend populated explicitly by the caller, without disk or buffer side effects.
#[derive(Default)]
pub struct InMemoryBackend {
    state: RefCell<BackendState>,
    person_saves: RefCell<Vec<(PathBuf, String)>>,
    checkpoints_refused: Cell<Option<&'static str>>,
}

impl InMemoryBackend {
    pub fn person_saves(&self) -> Vec<(PathBuf, String)> {
        self.person_saves.borrow().clone()
    }
}

impl BackendState {
    fn live_turn(&mut self, session: &SessionKey) -> Option<&mut MemoryTurn> {
        let turns = &self.turns;
        self.history
            .iter_mut()
            .rev()
            .find(|turn| turn.session == *session && turns.contains_key(&turn.id))
    }

    fn checkpoint(&mut self, session: &SessionKey, path: &Path, before: Option<String>) {
        let hash = before
            .as_ref()
            .map_or_else(String::new, |text| content_hash(text.as_bytes()));
        let Some(turn) = self.live_turn(session) else {
            return;
        };
        let turn_no = turn.turn_no;
        turn.files
            .entry(path.to_path_buf())
            .or_insert_with(|| Checkpoint {
                turn_no,
                before_hash: hash.clone(),
                ..Default::default()
            });
        if let Some(text) = before {
            self.checkpoint_texts.insert(hash, text);
        }
    }

    fn record_write(&mut self, session: &SessionKey, path: &Path, unreported: bool) {
        let after = self.files.get(path).cloned();
        let hash = after.map_or_else(String::new, |text| {
            let hash = content_hash(text.as_bytes());
            self.checkpoint_texts.insert(hash.clone(), text);
            hash
        });
        let Some(turn) = self.live_turn(session) else {
            return;
        };
        let before = turn.start.get(path).cloned();
        self.checkpoint(session, path, before);
        if let Some(checkpoint) = self
            .live_turn(session)
            .and_then(|turn| turn.files.get_mut(path))
        {
            checkpoint.left_hash = Some(hash);
            checkpoint.unreported |= unreported;
        }
    }

    fn plan_rewind(&self, session: &SessionKey, to_before_turn_no: u32) -> Result<RewindPlan> {
        ensure!(
            !self.turns.values().any(|live| live == session),
            "the agent is still working; stop it before rewinding"
        );
        let turns: Vec<_> = self
            .history
            .iter()
            .filter(|turn| turn.session == *session && turn.turn_no >= to_before_turn_no)
            .collect();
        ensure!(
            turns.first().map(|turn| turn.turn_no) == Some(to_before_turn_no),
            "the session has no turn {to_before_turn_no}"
        );
        if let Some(turn) = turns.iter().find(|turn| turn.checkpoints_lost) {
            return Err(anyhow!(
                "the checkpoints of turn {} are no longer kept",
                turn.turn_no
            ));
        }
        let mut files: BTreeMap<PathBuf, Vec<Checkpoint>> = BTreeMap::new();
        for turn in &turns {
            for (path, checkpoint) in &turn.files {
                files
                    .entry(path.clone())
                    .or_default()
                    .push(checkpoint.clone());
            }
        }
        let mut others: collections::HashMap<_, Vec<_>> = Default::default();
        for turn in self.history.iter().rev() {
            if turn.session == *session {
                continue;
            }
            for (path, checkpoint) in &turn.files {
                if let Some(left) = &checkpoint.left_hash {
                    others.entry(path.clone()).or_default().push((
                        crate::disk_backend::session_id(&turn.session),
                        turn.session.clone(),
                        left.clone(),
                    ));
                }
            }
        }
        let input = RewindInput {
            session: session.clone(),
            to_before_turn_no,
            turns: turns.iter().map(|turn| turn.turn_no).collect(),
            incomplete_turns: Vec::new(),
            changed_earlier: Some(
                self.history
                    .iter()
                    .filter(|turn| turn.session == *session && turn.turn_no < to_before_turn_no)
                    .flat_map(|turn| turn.files.keys().cloned())
                    .collect(),
            ),
            files,
            others,
        };
        Ok(plan_rewind(
            input,
            &|path| Ok(FileState::from_text(self.files.get(path).cloned())),
            &|hash| {
                self.checkpoint_texts
                    .get(hash)
                    .cloned()
                    .ok_or_else(|| anyhow!("missing checkpoint"))
            },
        ))
    }

    /// Write files as a decision does, and let the latest checkpoints follow it.
    fn write_files(&mut self, files: &[(PathBuf, Option<String>, Option<String>)]) {
        let hash = |text: &Option<String>| {
            text.as_ref()
                .map_or_else(String::new, |text| content_hash(text.as_bytes()))
        };
        for (path, before, after) in files {
            match after {
                Some(text) => self.files.insert(path.clone(), text.clone()),
                None => self.files.remove(path),
            };
            let mut followed: Vec<SessionKey> = Vec::new();
            for turn in self.history.iter_mut().rev() {
                if followed.contains(&turn.session) {
                    continue;
                }
                if let Some(checkpoint) = turn.files.get_mut(path) {
                    followed.push(turn.session.clone());
                    if checkpoint.left_hash == Some(hash(before)) {
                        checkpoint.left_hash = Some(hash(after));
                    }
                }
            }
        }
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

impl InMemoryBackend {
    /// Change a file of the pretend disk; `None` deletes it. Follow it with `record_agent_write`
    /// to make it an agent's reported write.
    pub fn set_file(&self, path: impl Into<PathBuf>, content: Option<&str>) {
        let mut state = self.state.borrow_mut();
        match content {
            Some(content) => state.files.insert(path.into(), content.to_owned()),
            None => state.files.remove(&path.into()),
        };
    }

    /// Act as if the turn's checkpoints had expired.
    pub fn lose_checkpoints(&self, turn: TurnId) {
        if let Some(turn) = self
            .state
            .borrow_mut()
            .history
            .iter_mut()
            .find(|entry| entry.id == turn)
        {
            turn.checkpoints_lost = true;
        }
    }

    /// Act as if the ledger could not keep checkpoints.
    pub fn refuse_checkpoints(&self, reason: &'static str) {
        self.checkpoints_refused.set(Some(reason));
    }

    pub fn file(&self, path: &Path) -> Option<String> {
        self.state.borrow().files.get(path).cloned()
    }

    pub fn insert_hunk(
        &self,
        path: PathBuf,
        hunk: AgentHunk,
        baseline: String,
        agent: String,
        current: String,
    ) -> Result<()> {
        let mut state = self.state.borrow_mut();
        ensure!(!state.hunks.contains_key(&hunk.id), "duplicate hunk id");
        let pending = matches!(hunk.status, HunkStatus::Pending);
        state.hunks.insert(
            hunk.id,
            MemoryHunk {
                hunk,
                path,
                document: Document {
                    baseline,
                    agent,
                    current,
                    pending,
                    revision: 0,
                },
            },
        );
        Ok(())
    }

    pub fn current(&self, id: HunkId) -> Option<String> {
        self.state
            .borrow()
            .hunks
            .get(&id)
            .map(|entry| entry.document.current.clone())
    }

    pub fn set_current(&self, id: HunkId, current: String) -> Result<()> {
        let mut state = self.state.borrow_mut();
        let entry = state
            .hunks
            .get_mut(&id)
            .ok_or_else(|| anyhow!("unknown hunk"))?;
        entry.document.current = current;
        entry.document.revision += 1;
        Ok(())
    }

    fn decide(
        &self,
        epoch: ReviewEpoch,
        ids: &[HunkId],
        how: Option<Resolution>,
        resolve: bool,
    ) -> Result<DecisionId> {
        let mut state = self.state.borrow_mut();
        let session = state
            .epochs
            .get(&epoch)
            .ok_or_else(|| anyhow!("unknown review epoch"))?
            .clone();
        ensure!(!ids.is_empty(), "no hunks supplied");
        let mut before = Vec::with_capacity(ids.len());
        for (index, id) in ids.iter().enumerate() {
            ensure!(!ids[..index].contains(id), "duplicate hunk id");
            let entry = state.hunks.get(id).ok_or_else(|| anyhow!("unknown hunk"))?;
            ensure!(
                entry.hunk.session == session,
                "epoch belongs to another session"
            );
            match how {
                None | Some(Resolution::RestoreBaseline) => {
                    ensure!(
                        matches!(entry.hunk.status, HunkStatus::Pending)
                            || (resolve
                                && matches!(entry.hunk.status, HunkStatus::Conflicted { .. })),
                        "hunk is not pending or conflicted"
                    );
                    if matches!(how, Some(Resolution::RestoreBaseline)) {
                        ensure!(
                            entry.hunk.baseline_source != BaselineSource::Unavailable,
                            "baseline unavailable"
                        );
                        ensure!(
                            resolve || entry.document.current.starts_with(&entry.document.agent),
                            "human edit conflicts with hunk"
                        );
                    }
                }
                Some(Resolution::KeepMine | Resolution::TakeAgent) => ensure!(
                    matches!(entry.hunk.status, HunkStatus::Conflicted { .. }),
                    "hunk is not conflicted"
                ),
            }
            before.push(entry.clone());
        }
        let mut revisions = Vec::with_capacity(ids.len());
        for id in ids {
            let entry = state
                .hunks
                .get_mut(id)
                .ok_or_else(|| anyhow!("unknown hunk"))?;
            match how {
                None | Some(Resolution::KeepMine) => {
                    entry.document.baseline = entry.document.current.clone();
                    entry.hunk.status = HunkStatus::Accepted;
                }
                Some(Resolution::RestoreBaseline) => {
                    let suffix = entry
                        .document
                        .current
                        .strip_prefix(&entry.document.agent)
                        .unwrap_or("");
                    entry.document.current = format!("{}{suffix}", entry.document.baseline);
                    entry.hunk.status = HunkStatus::Rejected;
                }
                Some(Resolution::TakeAgent) => {
                    entry.document.current = entry.document.agent.clone();
                    entry.hunk.status = HunkStatus::Pending;
                }
            }
            entry.document.pending = matches!(entry.hunk.status, HunkStatus::Pending);
            entry.document.revision += 1;
            revisions.push((*id, entry.document.revision));
        }
        let id = DecisionId(state.next_decision);
        state.next_decision += 1;
        state.decisions.insert(
            id,
            MemoryDecision {
                epoch,
                before,
                revisions,
                files: Vec::new(),
                undone: false,
            },
        );
        state.decision_order.push(id);
        Ok(id)
    }

    fn notify_decision(&self, id: DecisionId, cx: &mut Context<AgentChangeTracker>) {
        let paths = self
            .state
            .borrow()
            .decisions
            .get(&id)
            .map(|decision| {
                decision
                    .before
                    .iter()
                    .map(|entry| entry.hunk.path.clone())
                    .collect()
            })
            .unwrap_or_default();
        cx.emit(ChangeEvent::HunksChanged { paths });
        cx.notify();
    }

    fn undo_decision(&self, id: DecisionId) -> Result<()> {
        let mut state = self.state.borrow_mut();
        let decision = state
            .decisions
            .get(&id)
            .ok_or_else(|| anyhow!("unknown decision"))?;
        ensure!(!decision.undone, "decision already undone");
        for (hunk, revision) in &decision.revisions {
            ensure!(
                state
                    .hunks
                    .get(hunk)
                    .is_some_and(|entry| entry.document.revision == *revision),
                "decision conflicts with later changes"
            );
        }
        for (path, _, after) in &decision.files {
            ensure!(
                state.files.get(path) == after.as_ref(),
                "{} changed after the decision",
                path.display()
            );
        }
        let files: Vec<_> = decision
            .files
            .iter()
            .map(|(path, before, after)| (path.clone(), after.clone(), before.clone()))
            .collect();
        let before = decision.before.clone();
        state.write_files(&files);
        for entry in before {
            state.hunks.insert(entry.hunk.id, entry);
        }
        state
            .decisions
            .get_mut(&id)
            .ok_or_else(|| anyhow!("unknown decision"))?
            .undone = true;
        Ok(())
    }
}

impl ChangeTrackerBackend for InMemoryBackend {
    fn note_person_saved(
        &self,
        path: &Path,
        content: String,
        _cx: &mut Context<AgentChangeTracker>,
    ) {
        self.person_saves
            .borrow_mut()
            .push((path.to_path_buf(), content));
    }
    fn begin_turn(
        &self,
        session: SessionKey,
        _worktrees: &[Arc<Path>],
        _cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<TurnId>> {
        let mut state = self.state.borrow_mut();
        let id = TurnId(state.next_turn);
        state.next_turn += 1;
        let turn_no = 1 + state
            .history
            .iter()
            .filter(|turn| turn.session == session)
            .count() as u32;
        let start = state.files.clone();
        state.history.push(MemoryTurn {
            id,
            session: session.clone(),
            turn_no,
            start,
            files: BTreeMap::new(),
            outcome: None,
            record: None,
            prompt: None,
            checkpoints_lost: false,
        });
        state.turns.insert(id, session);
        Task::ready(Ok(id))
    }
    fn capture_baseline(
        &self,
        session: &SessionKey,
        path: &Path,
        _cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<BaselineSource>> {
        let mut state = self.state.borrow_mut();
        let before = state.files.get(path).cloned();
        if state.live_turn(session).is_some() {
            state.checkpoint(session, path, before.clone());
        }
        Task::ready(
            state
                .hunks
                .values()
                .find(|entry| &entry.hunk.session == session && entry.path == path)
                .map(|entry| entry.hunk.baseline_source)
                .or(before.map(|_| BaselineSource::PreWrite))
                .ok_or_else(|| anyhow!("no in-memory hunk for path")),
        )
    }
    fn record_agent_write(
        &self,
        session: &SessionKey,
        path: &Path,
        _tool_use_id: Option<&str>,
        cx: &mut Context<AgentChangeTracker>,
    ) {
        self.state.borrow_mut().record_write(session, path, false);
        let state = self.state.borrow();
        if let Some(entry) = state
            .hunks
            .values()
            .find(|entry| &entry.hunk.session == session && entry.path == path)
        {
            cx.emit(ChangeEvent::WriteObserved {
                path: entry.hunk.path.clone(),
                session: session.clone(),
                at: std::time::Instant::now(),
            });
        }
    }
    fn end_turn(&self, turn: TurnId, end: TurnEnd, cx: &mut Context<AgentChangeTracker>) {
        let mut state = self.state.borrow_mut();
        if let Some(session) = state.turns.get(&turn).cloned() {
            let start = state
                .live_turn(&session)
                .map(|turn| turn.start.clone())
                .unwrap_or_default();
            let mut paths: Vec<PathBuf> = start.keys().chain(state.files.keys()).cloned().collect();
            paths.sort();
            paths.dedup();
            for path in paths {
                let now = state.files.get(&path);
                let left = now.map_or_else(String::new, |text| content_hash(text.as_bytes()));
                let recorded = state
                    .live_turn(&session)
                    .and_then(|turn| turn.files.get(&path))
                    .and_then(|checkpoint| checkpoint.left_hash.clone());
                let changed = match recorded {
                    Some(recorded) => recorded != left,
                    None => state.files.get(&path) != start.get(&path),
                };
                if changed {
                    state.record_write(&session, &path, true);
                }
            }
            if let Some(turn) = state.live_turn(&session) {
                turn.files.retain(|_, checkpoint| {
                    checkpoint
                        .left_hash
                        .as_ref()
                        .is_some_and(|left| *left != checkpoint.before_hash)
                });
                turn.outcome.get_or_insert(match end {
                    TurnEnd::Done => TurnOutcome::Completed,
                    TurnEnd::Interrupted | TurnEnd::Crashed { .. } => TurnOutcome::Stopped,
                });
            }
            state.turns.remove(&turn);
            if !matches!(end, TurnEnd::Done) {
                for entry in state
                    .hunks
                    .values_mut()
                    .filter(|entry| entry.hunk.session == session)
                {
                    entry.hunk.partial = true;
                }
            }
            let hunks: Vec<_> = state
                .hunks
                .values()
                .filter(|entry| {
                    entry.hunk.session == session
                        && matches!(entry.hunk.status, HunkStatus::Pending)
                })
                .collect();
            let files = hunks
                .iter()
                .map(|entry| &entry.hunk.path)
                .collect::<std::collections::HashSet<_>>()
                .len();
            cx.emit(ChangeEvent::SessionSummary {
                session: session.clone(),
                pending: hunks.len(),
                files,
            });
            cx.emit(ChangeEvent::TurnsChanged { session });
        }
    }
    fn hunks(&self, filter: HunkFilter, _cx: &App) -> Vec<AgentHunk> {
        let state = self.state.borrow();
        state
            .hunks
            .values()
            .filter(|entry| match &filter {
                HunkFilter::Session(session) => &entry.hunk.session == session,
                HunkFilter::Path(path) => &entry.hunk.path == path,
                HunkFilter::Project => true,
                HunkFilter::PendingOnly => matches!(entry.hunk.status, HunkStatus::Pending),
                HunkFilter::Turn(id) => state.history.iter().any(|turn| {
                    turn.id == *id
                        && turn.session == entry.hunk.session
                        && turn.files.contains_key(&entry.path)
                }),
            })
            .map(|entry| entry.hunk.clone())
            .collect()
    }
    fn hunk_text(&self, id: HunkId, _cx: &App) -> Option<HunkText> {
        let state = self.state.borrow();
        let document = &state.hunks.get(&id)?.document;
        Some(HunkText {
            before: document.baseline.clone(),
            after: document.current.clone(),
        })
    }
    fn without(&self, ids: &[HunkId]) -> Result<Vec<FileWithout>> {
        let state = self.state.borrow();
        ids.iter()
            .map(|id| {
                let entry = state.hunks.get(id).ok_or_else(|| anyhow!("unknown hunk"))?;
                Ok(FileWithout {
                    abs_path: entry.path.clone(),
                    text: Some(entry.document.baseline.clone()),
                })
            })
            .collect()
    }
    fn turn_start(&self, turn: TurnId, _cx: &App) -> Task<Result<TurnStart>> {
        let state = self.state.borrow();
        let Some(turn) = state.history.iter().find(|entry| entry.id == turn) else {
            return Task::ready(Err(anyhow!("unknown turn")));
        };
        Task::ready(Ok(TurnStart {
            files: turn
                .files
                .keys()
                .map(|path| FileWithout {
                    abs_path: path.clone(),
                    text: turn.start.get(path).cloned(),
                })
                .collect(),
            unknown: Vec::new(),
        }))
    }
    fn open_review_epoch(
        &self,
        session: SessionKey,
        _cx: &mut Context<AgentChangeTracker>,
    ) -> ReviewEpoch {
        let mut state = self.state.borrow_mut();
        let epoch = ReviewEpoch(state.next_epoch);
        state.next_epoch += 1;
        state.epochs.insert(epoch, session);
        epoch
    }
    fn inline_epoch(
        &self,
        session: &SessionKey,
        cx: &mut Context<AgentChangeTracker>,
    ) -> ReviewEpoch {
        if let Some(epoch) = self.state.borrow().inline_epochs.get(session).copied() {
            return epoch;
        }
        let epoch = self.open_review_epoch(session.clone(), cx);
        self.state
            .borrow_mut()
            .inline_epochs
            .insert(session.clone(), epoch);
        epoch
    }
    fn accept(
        &self,
        epoch: ReviewEpoch,
        ids: &[HunkId],
        cx: &mut Context<AgentChangeTracker>,
    ) -> Result<DecisionId> {
        let id = self.decide(epoch, ids, None, false)?;
        cx.emit(ChangeEvent::DecisionApplied { id });
        self.notify_decision(id, cx);
        Ok(id)
    }
    fn reject(
        &self,
        epoch: ReviewEpoch,
        ids: &[HunkId],
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>> {
        let result = self.decide(epoch, ids, Some(Resolution::RestoreBaseline), false);
        if let Ok(id) = result {
            cx.emit(ChangeEvent::DecisionApplied { id });
            self.notify_decision(id, cx);
        }
        Task::ready(result)
    }
    fn resolve(
        &self,
        epoch: ReviewEpoch,
        id: HunkId,
        how: Resolution,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>> {
        let result = self.decide(epoch, &[id], Some(how), true);
        if let Ok(id) = result {
            cx.emit(ChangeEvent::DecisionApplied { id });
            self.notify_decision(id, cx);
        }
        Task::ready(result)
    }
    fn undo(&self, id: DecisionId, cx: &mut Context<AgentChangeTracker>) -> Task<Result<()>> {
        let result = self.undo_decision(id);
        if result.is_ok() {
            self.notify_decision(id, cx);
        }
        Task::ready(result)
    }
    fn undo_last(
        &self,
        epoch: ReviewEpoch,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<Option<DecisionId>>> {
        let id = {
            let state = self.state.borrow();
            if !state.epochs.contains_key(&epoch) {
                return Task::ready(Err(anyhow!("unknown review epoch")));
            }
            state.decision_order.iter().rev().copied().find(|id| {
                state
                    .decisions
                    .get(id)
                    .is_some_and(|decision| decision.epoch == epoch && !decision.undone)
            })
        };
        let result = id.map(|id| self.undo_decision(id).map(|()| id)).transpose();
        if let Ok(Some(id)) = result {
            self.notify_decision(id, cx);
        }
        Task::ready(result)
    }

    fn checkpoints_unavailable(&self, _cx: &App) -> Option<gpui::SharedString> {
        self.checkpoints_refused.get().map(Into::into)
    }

    fn rewind_plan(
        &self,
        session: &SessionKey,
        to_before_turn_no: u32,
        _cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<RewindPlan>> {
        Task::ready(self.state.borrow().plan_rewind(session, to_before_turn_no))
    }

    fn rewind(
        &self,
        plan: RewindPlan,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<RewindOutcome>> {
        let result = (|| {
            ensure!(!plan.restore.is_empty(), "there is no file to rewind");
            let mut state = self.state.borrow_mut();
            let now = state.plan_rewind(&plan.session, plan.to_before_turn_no)?;
            ensure!(
                now.turns == plan.turns,
                "the session ran another turn since this rewind was planned"
            );
            let changed: Vec<_> = plan
                .restore
                .iter()
                .filter(|file| !now.restore.contains(file))
                .map(|file| {
                    (
                        file.abs_path.clone(),
                        "changed since the rewind was planned".to_owned(),
                    )
                })
                .collect();
            if !changed.is_empty() {
                return Err(RewindFailed { files: changed }.into());
            }
            let files: Vec<_> = plan
                .restore
                .iter()
                .map(|file| {
                    (
                        file.abs_path.clone(),
                        file.current.clone(),
                        file.target.clone(),
                    )
                })
                .collect();
            state.write_files(&files);
            let mut before = Vec::new();
            let mut revisions = Vec::new();
            for file in &plan.restore {
                for entry in state.hunks.values_mut().filter(|entry| {
                    entry.path == file.abs_path && entry.hunk.session == plan.session
                }) {
                    before.push(entry.clone());
                    let target = file.target.clone().unwrap_or_default();
                    if file.nothing_earlier {
                        entry.document.baseline = target.clone();
                    }
                    entry.document.pending = entry.document.baseline != target;
                    entry.hunk.status = if entry.document.pending {
                        HunkStatus::Pending
                    } else {
                        HunkStatus::Rejected
                    };
                    entry.document.agent = target.clone();
                    entry.document.current = target;
                    entry.document.revision += 1;
                    revisions.push((entry.hunk.id, entry.document.revision));
                }
            }
            let epoch = ReviewEpoch(state.next_epoch);
            state.next_epoch += 1;
            state.epochs.insert(epoch, plan.session.clone());
            let decision = DecisionId(state.next_decision);
            state.next_decision += 1;
            state.decisions.insert(
                decision,
                MemoryDecision {
                    epoch,
                    before,
                    revisions,
                    files,
                    undone: false,
                },
            );
            state.decision_order.push(decision);
            Ok(RewindOutcome {
                decision,
                files: plan.restore.into_iter().map(|file| file.abs_path).collect(),
            })
        })();
        if let Ok(outcome) = &result {
            cx.emit(ChangeEvent::DecisionApplied {
                id: outcome.decision,
            });
            self.notify_decision(outcome.decision, cx);
        }
        Task::ready(result)
    }

    fn record_turn(
        &self,
        turn: TurnId,
        record: TurnRecord,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<()>> {
        let mut state = self.state.borrow_mut();
        let Some(turn) = state.history.iter_mut().find(|entry| entry.id == turn) else {
            return Task::ready(Err(anyhow!("the turn was never started")));
        };
        turn.outcome = Some(record.outcome);
        turn.record = Some(record);
        cx.emit(ChangeEvent::TurnsChanged {
            session: turn.session.clone(),
        });
        Task::ready(Ok(()))
    }

    fn describe_turn(
        &self,
        turn: TurnId,
        prompt: TurnPrompt,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<()>> {
        let mut state = self.state.borrow_mut();
        let Some(turn) = state.history.iter_mut().find(|entry| entry.id == turn) else {
            return Task::ready(Err(anyhow!("the turn was never started")));
        };
        turn.prompt = Some(prompt);
        cx.emit(ChangeEvent::TurnsChanged {
            session: turn.session.clone(),
        });
        Task::ready(Ok(()))
    }

    fn turn_records(&self, session: &SessionKey, _cx: &App) -> Task<Result<Vec<StoredTurnRecord>>> {
        let state = self.state.borrow();
        Task::ready(Ok(state
            .history
            .iter()
            .filter(|turn| turn.session == *session)
            .filter_map(|turn| {
                Some(StoredTurnRecord {
                    turn_no: turn.turn_no,
                    turn_id: turn.id,
                    record: turn.record.clone()?,
                })
            })
            .collect()))
    }

    fn turns(&self, session: &SessionKey, _cx: &App) -> Task<Result<Vec<TurnSummary>>> {
        let state = self.state.borrow();
        let text = |hash: &str| {
            state
                .checkpoint_texts
                .get(hash)
                .map(String::as_str)
                .unwrap_or_default()
        };
        Task::ready(Ok(state
            .history
            .iter()
            .filter(|turn| turn.session == *session)
            .map(|turn| {
                let (additions, deletions) = turn
                    .files
                    .values()
                    .map(|file| {
                        let left = file.left_hash.as_deref().unwrap_or(&file.before_hash);
                        line_changes(text(&file.before_hash), text(left))
                    })
                    .fold((0, 0), |total, change| {
                        (total.0 + change.0, total.1 + change.1)
                    });
                TurnSummary {
                    turn_no: turn.turn_no,
                    turn_id: turn.id,
                    started_at: turn.record.as_ref().map_or(0, |record| record.started_at),
                    outcome: turn.outcome,
                    files: turn.files.len() as u32,
                    additions,
                    deletions,
                    check_passed: turn.record.as_ref().and_then(|record| record.check_passed),
                    checkpointed: !turn.checkpoints_lost,
                    prompt: turn.prompt.clone(),
                }
            })
            .collect()))
    }

    fn piece_stats(&self, model: Option<String>, _cx: &App) -> Task<Result<Vec<PieceStats>>> {
        let state = self.state.borrow();
        let events = state.history.iter().flat_map(|turn| {
            turn.record
                .iter()
                .filter(|record| model.is_none() || record.model == model)
                .flat_map(|record| &record.tools)
                .map(|event| (turn.id.0, event.pieces.as_slice()))
        });
        Task::ready(Ok(summarize_pieces(events)))
    }

    fn add_note(&self, note: NewNote, _cx: &App) -> Task<Result<NoteId>> {
        let mut state = self.state.borrow_mut();
        let Some(file) = state
            .files
            .get(&note.abs_path)
            .map(|text| NotedFile::new(text.as_bytes()))
        else {
            return Task::ready(Err(anyhow!("no in-memory file for the note")));
        };
        let body = clean_note_text(&note.body);
        let symbol_path = clean_note_text(&note.symbol_path);
        if body.is_empty() || symbol_path.is_empty() {
            return Task::ready(Err(anyhow!("a note needs text and a symbol")));
        }
        let turn_no = state
            .history
            .iter()
            .find(|turn| Some(turn.id) == note.turn)
            .map(|turn| turn.turn_no);
        let id = NoteId(state.notes.last().map_or(1, |(_, note, _)| note.id.0 + 1));
        state.notes.push((
            note.project_root,
            OverlayNote {
                id,
                symbol_path,
                abs_path: note.abs_path,
                kind: note.kind,
                body,
                session: note
                    .session
                    .as_ref()
                    .map(|session| crate::disk_backend::session_id(session).into()),
                turn: note.turn,
                turn_no,
                created_at: unix_now(),
                stale: false,
            },
            file,
        ));
        Task::ready(Ok(id))
    }

    fn notes_for_symbol(
        &self,
        project_root: &Path,
        abs_path: &Path,
        symbol_path: &str,
        current_text: &str,
        _cx: &App,
    ) -> Task<Result<Vec<OverlayNote>>> {
        let symbol_path = clean_note_text(symbol_path);
        let current = NotedFile::new(current_text.as_bytes());
        Task::ready(Ok(self
            .state
            .borrow()
            .notes
            .iter()
            .filter(|(root, note, _)| {
                root == project_root && note.symbol_path == symbol_path && note.abs_path == abs_path
            })
            .map(|(_, note, noted)| OverlayNote {
                stale: noted.changed_a_lot(&current),
                ..note.clone()
            })
            .collect()))
    }

    fn notes_for_project(&self, project_root: &Path, _cx: &App) -> Task<Result<Vec<OverlayNote>>> {
        let state = self.state.borrow();
        Task::ready(Ok(state
            .notes
            .iter()
            .filter(|(root, ..)| root == project_root)
            .map(|(_, note, noted)| OverlayNote {
                stale: state
                    .files
                    .get(&note.abs_path)
                    .is_none_or(|text| noted.changed_a_lot(&NotedFile::new(text.as_bytes()))),
                ..note.clone()
            })
            .collect()))
    }

    fn forget_note(&self, id: NoteId, _cx: &App) -> Task<Result<()>> {
        self.state
            .borrow_mut()
            .notes
            .retain(|(_, note, _)| note.id != id);
        Task::ready(Ok(()))
    }
}

#[cfg(test)]
mod contract_fixture {
    use super::*;
    use crate::contract_tests::{self, TrackerContract};

    struct Fixture {
        backend: InMemoryBackend,
        session: SessionKey,
    }
    impl Default for Fixture {
        fn default() -> Self {
            Self {
                backend: InMemoryBackend::default(),
                session: SessionKey {
                    session_id: "fixture".into(),
                    provider: "test".into(),
                    label: "fixture".into(),
                },
            }
        }
    }
    impl TrackerContract for Fixture {
        type Epoch = ReviewEpoch;
        type Decision = DecisionId;
        type Hunks = Vec<(HunkId, HunkStatus)>;
        fn initialize(&mut self, baseline: &str) {
            let hunk = AgentHunk {
                id: HunkId(0),
                session: self.session.clone(),
                path: project::ProjectPath::root_path(project::WorktreeId::from_usize(0)),
                status: HunkStatus::Pending,
                baseline_range: text::Point::zero()..text::Point::zero(),
                current_range: text::Anchor::min_max_range_for_buffer(
                    text::BufferId::new(1).expect("buffer id"),
                ),
                additions: 1,
                deletions: 1,
                baseline_source: BaselineSource::PreWrite,
                partial: false,
            };
            self.backend
                .insert_hunk(
                    "/fixture".into(),
                    hunk,
                    baseline.into(),
                    baseline.into(),
                    baseline.into(),
                )
                .expect("insert fixture");
        }
        fn agent_write(&mut self, text: &str) {
            let mut state = self.backend.state.borrow_mut();
            let entry = state.hunks.get_mut(&HunkId(0)).expect("fixture hunk");
            entry.document.agent = text.into();
            entry.document.current = text.into();
            entry.document.pending = true;
            entry.document.revision += 1;
            entry.hunk.status = HunkStatus::Pending;
        }
        fn human_append(&mut self, text: &str) {
            let mut state = self.backend.state.borrow_mut();
            let entry = state.hunks.get_mut(&HunkId(0)).expect("fixture hunk");
            entry.document.current.push_str(text);
            entry.document.revision += 1;
        }
        fn open_epoch(&mut self) -> ReviewEpoch {
            let mut state = self.backend.state.borrow_mut();
            let epoch = ReviewEpoch(state.next_epoch);
            state.next_epoch += 1;
            state.epochs.insert(epoch, self.session.clone());
            epoch
        }
        fn accept_all(&mut self, epoch: ReviewEpoch) -> DecisionId {
            self.backend
                .decide(epoch, &[HunkId(0)], None, false)
                .expect("accept")
        }
        fn reject_all(&mut self, epoch: ReviewEpoch) -> DecisionId {
            self.backend
                .decide(
                    epoch,
                    &[HunkId(0)],
                    Some(Resolution::RestoreBaseline),
                    false,
                )
                .expect("reject")
        }
        fn undo(&mut self, decision: DecisionId) -> Result<()> {
            self.backend.undo_decision(decision)
        }
        fn undo_last(&mut self, epoch: ReviewEpoch) -> Result<Option<DecisionId>> {
            let id = {
                let state = self.backend.state.borrow();
                state.decision_order.iter().rev().copied().find(|id| {
                    state
                        .decisions
                        .get(id)
                        .is_some_and(|decision| decision.epoch == epoch && !decision.undone)
                })
            };
            if let Some(id) = id {
                self.backend.undo_decision(id)?;
            }
            Ok(id)
        }
        fn restart(&mut self) {
            let snapshot = self.backend.state.borrow().clone();
            self.backend = InMemoryBackend {
                state: RefCell::new(snapshot),
                ..InMemoryBackend::default()
            };
        }
        fn baseline(&self) -> String {
            self.backend
                .state
                .borrow()
                .hunks
                .get(&HunkId(0))
                .expect("fixture hunk")
                .document
                .baseline
                .clone()
        }
        fn current(&self) -> String {
            self.backend.current(HunkId(0)).expect("fixture hunk")
        }
        fn hunks(&self) -> Self::Hunks {
            self.backend
                .state
                .borrow()
                .hunks
                .values()
                .map(|entry| (entry.hunk.id, entry.hunk.status.clone()))
                .collect()
        }
    }

    #[test]
    fn in_memory_backend_satisfies_contract() {
        contract_tests::contract(Fixture::default);
    }
}
