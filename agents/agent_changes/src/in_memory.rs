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
    AgentChangeTracker, AgentHunk, BaselineSource, ChangeEvent, ChangeTrackerBackend, HunkFilter,
    HunkId, HunkStatus, HunkText, Resolution, SessionKey, TurnEnd, TurnId,
};
use gpui::{App, Context, Task};
use std::{
    cell::RefCell,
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
    undone: bool,
}

#[derive(Clone, Default)]
struct BackendState {
    hunks: HashMap<HunkId, MemoryHunk>,
    epochs: HashMap<ReviewEpoch, SessionKey>,
    inline_epochs: HashMap<SessionKey, ReviewEpoch>,
    decisions: HashMap<DecisionId, MemoryDecision>,
    decision_order: Vec<DecisionId>,
    turns: HashMap<TurnId, SessionKey>,
    next_epoch: u64,
    next_turn: u64,
    next_decision: u64,
}

/// A test backend populated explicitly by the caller, without disk or buffer side effects.
#[derive(Default)]
pub struct InMemoryBackend {
    state: RefCell<BackendState>,
}

impl InMemoryBackend {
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
        let before = decision.before.clone();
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
    fn begin_turn(
        &self,
        session: SessionKey,
        _worktrees: &[Arc<Path>],
        _cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<TurnId>> {
        let mut state = self.state.borrow_mut();
        let id = TurnId(state.next_turn);
        state.next_turn += 1;
        state.turns.insert(id, session);
        Task::ready(Ok(id))
    }
    fn capture_baseline(
        &self,
        session: &SessionKey,
        path: &Path,
        _cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<BaselineSource>> {
        let state = self.state.borrow();
        Task::ready(
            state
                .hunks
                .values()
                .find(|entry| &entry.hunk.session == session && entry.path == path)
                .map(|entry| entry.hunk.baseline_source)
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
        if let Some(session) = state.turns.remove(&turn) {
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
                session,
                pending: hunks.len(),
                files,
            });
        }
    }
    fn hunks(&self, filter: HunkFilter, _cx: &App) -> Vec<AgentHunk> {
        self.state
            .borrow()
            .hunks
            .values()
            .filter(|entry| match &filter {
                HunkFilter::Session(session) => &entry.hunk.session == session,
                HunkFilter::Path(path) => &entry.hunk.path == path,
                HunkFilter::Project => true,
                HunkFilter::PendingOnly => matches!(entry.hunk.status, HunkStatus::Pending),
            })
            .map(|entry| entry.hunk.clone())
            .collect()
    }
    fn hunk_text(&self, _id: HunkId, _cx: &App) -> Option<HunkText> {
        None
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
