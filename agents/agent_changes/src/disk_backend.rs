use std::{
    cell::RefCell,
    collections::BTreeMap,
    hash::{Hash as _, Hasher as _},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::{HashMap, HashSet};
use futures::{
    FutureExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    future::Shared,
};
use gpui::{App, AppContext as _, Context, Task};
use project::ProjectPath;
use text::{Bias, BufferId, Point};
use util::ResultExt as _;

use crate::{
    AgentChangeTracker, AgentHunk, BaselineSource, ChangeEvent, ChangeTrackerBackend,
    ConflictSource, DecisionId, HunkFilter, HunkId, HunkStatus, Resolution, ReviewEpoch,
    SessionKey, TurnEnd, TurnId,
    baseline::TurnBaselines,
    layers::{FileDecision, FileLayers},
    ledger::{Ledger, LedgerSnapshot, StoredSession},
    review::{LayerId, Origin, ReviewStatus},
};

/// Places a file in the open project, so hunks can carry a [`ProjectPath`] and buffer anchors.
/// The review plugin provides it; the tracker itself knows only absolute paths.
pub trait PathResolver: 'static {
    fn project_path(&self, abs_path: &Path, cx: &App) -> Option<ProjectPath>;
    /// The open buffer for the file, if any.
    fn buffer(&self, abs_path: &Path, cx: &App) -> Option<text::BufferSnapshot>;
}

/// The buffer id in `current_range` of a hunk whose file is not open: both anchors sit at the
/// start of a buffer that does not exist. Use `baseline_range` for such hunks.
pub fn unopened_buffer() -> BufferId {
    BufferId::from(std::num::NonZeroU64::MAX)
}

#[derive(Clone, Debug)]
struct LayerInfo {
    session: SessionKey,
    source: BaselineSource,
    created: bool,
}

struct TrackedFile {
    layers: FileLayers,
    info: HashMap<LayerId, LayerInfo>,
}

struct Capture {
    layer: LayerId,
    baseline: Option<String>,
    source: BaselineSource,
    created: bool,
}

struct Decision {
    epoch: ReviewEpoch,
    files: Vec<(PathBuf, FileDecision)>,
    undone: bool,
}

#[derive(Default)]
struct State {
    files: BTreeMap<PathBuf, TrackedFile>,
    /// Baselines captured at a pre-write gate whose write has not been seen yet.
    captures: HashMap<(SessionKey, PathBuf), Capture>,
    turns: HashMap<TurnId, (SessionKey, u64)>,
    turn_baselines: HashMap<SessionKey, Arc<TurnBaselines>>,
    partial: HashSet<SessionKey>,
    epochs: HashMap<ReviewEpoch, SessionKey>,
    inline_epochs: HashMap<SessionKey, ReviewEpoch>,
    decisions: HashMap<DecisionId, Decision>,
    decision_order: Vec<DecisionId>,
    next_turn: u64,
    next_epoch: u64,
    next_decision: u64,
}

enum LedgerWrite {
    SaveFile(PathBuf, FileLayers),
    EndTurn {
        turn: u64,
        session: String,
        status: &'static str,
    },
    Flush(oneshot::Sender<()>),
}

/// What [`DiskBackend::load`] read back after a restart: the ledger with every file reconciled
/// against the disk.
pub struct Restored {
    snapshot: LedgerSnapshot,
    disk: HashMap<PathBuf, Option<String>>,
}

/// The tracker backend over real files: baselines from pre-write gates, turn-start shadows and
/// the git index (02a §1.4), review state in the [`Ledger`], decisions written to disk.
pub struct DiskBackend {
    ledger: Arc<Ledger>,
    resolver: Rc<dyn PathResolver>,
    state: Rc<RefCell<State>>,
    writes: mpsc::UnboundedSender<LedgerWrite>,
    /// The latest recorded agent write. Each one waits for the one before, so two writes to a
    /// file are never applied out of order.
    last_agent_write: RefCell<Option<Shared<Task<()>>>>,
    _writer: Task<()>,
}

impl DiskBackend {
    /// Read the ledger and the current content of every file it tracks. Blocking; run it off the
    /// main thread.
    pub fn load(ledger: &Ledger) -> Result<Restored> {
        let snapshot = ledger.load()?;
        let mut disk = HashMap::default();
        for file in &snapshot.files {
            disk.insert(file.abs_path.clone(), read_text(&file.abs_path)?);
        }
        Ok(Restored { snapshot, disk })
    }

    pub fn new(
        ledger: Arc<Ledger>,
        restored: Restored,
        resolver: Rc<dyn PathResolver>,
        cx: &mut App,
    ) -> Result<Self> {
        let mut state = State::default();
        let sessions: HashMap<String, SessionKey> = restored
            .snapshot
            .sessions
            .iter()
            .map(|session| (session.id.clone(), session_key(session)))
            .collect();
        for session in &restored.snapshot.sessions {
            if session.end_status.as_deref() == Some("partial") {
                state.partial.insert(session_key(session));
            }
        }
        for file in restored.snapshot.files {
            let mut layers = file.layers;
            let mut info = HashMap::default();
            for stored in file
                .layer_info
                .iter()
                .chain(file.unsaved.iter().map(|(stored, _)| stored))
            {
                let session = sessions
                    .get(&stored.session_id)
                    .cloned()
                    .with_context(|| format!("layer of unknown session {}", stored.session_id))?;
                info.insert(
                    stored.id,
                    LayerInfo {
                        session,
                        source: stored.source,
                        created: stored.created,
                    },
                );
            }
            let disk = restored
                .disk
                .get(&file.abs_path)
                .cloned()
                .flatten()
                .unwrap_or_default();
            // The file changed while Moon was closed: nobody here wrote it.
            if layers.current() != disk {
                layers.external_edit(disk);
            }
            for (stored, captured) in file.unsaved {
                layers.recover_layer(stored.id, captured.unwrap_or_default())?;
            }
            state
                .files
                .insert(file.abs_path, TrackedFile { layers, info });
        }

        let (writes, mut queue) = mpsc::unbounded();
        let writer = cx.background_spawn({
            let ledger = ledger.clone();
            async move {
                // One writer, in order: a later save of a file must never land before an
                // earlier one.
                while let Some(write) = queue.next().await {
                    match write {
                        LedgerWrite::SaveFile(path, layers) => {
                            ledger.save_file(&path, &layers).log_err();
                        }
                        LedgerWrite::EndTurn {
                            turn,
                            session,
                            status,
                        } => {
                            let now = unix_now();
                            ledger.end_turn(turn, status, now).log_err();
                            ledger.end_session(&session, status, now).log_err();
                        }
                        LedgerWrite::Flush(done) => {
                            done.send(()).ok();
                        }
                    }
                }
            }
        });
        let backend = Self {
            ledger,
            resolver,
            state: Rc::new(RefCell::new(state)),
            writes,
            last_agent_write: RefCell::new(None),
            _writer: writer,
        };
        let paths: Vec<PathBuf> = backend.state.borrow().files.keys().cloned().collect();
        for path in paths {
            backend.save(&path);
        }
        Ok(backend)
    }

    /// Resolves once every agent write recorded so far is applied and every ledger write queued
    /// so far is on disk. Call it before quitting, so a restart sees the latest review state.
    pub fn flushed(&self) -> impl Future<Output = ()> + use<> {
        let agent_writes = self.last_agent_write.borrow().clone();
        let writes = self.writes.clone();
        async move {
            if let Some(agent_writes) = agent_writes {
                agent_writes.await;
            }
            let (done, flushed) = oneshot::channel();
            if writes.unbounded_send(LedgerWrite::Flush(done)).is_ok() {
                flushed.await.ok();
            }
        }
    }

    /// A person changed a file (the plugin reports buffer edits and saves).
    pub fn note_human_edit(
        &self,
        abs_path: &Path,
        content: String,
        cx: &mut Context<AgentChangeTracker>,
    ) {
        self.note_outside_edit(abs_path, content, Origin::Human, cx);
    }

    /// The file changed on disk without Moon writing it (the plugin reports watcher events).
    pub fn note_external_change(
        &self,
        abs_path: &Path,
        content: String,
        cx: &mut Context<AgentChangeTracker>,
    ) {
        self.note_outside_edit(abs_path, content, Origin::External, cx);
    }

    fn note_outside_edit(
        &self,
        abs_path: &Path,
        content: String,
        origin: Origin,
        cx: &mut Context<AgentChangeTracker>,
    ) {
        let path = normalize(abs_path);
        let changed = {
            let mut state = self.state.borrow_mut();
            if origin == Origin::Human {
                let sessions: Vec<SessionKey> = state.turn_baselines.keys().cloned().collect();
                for session in sessions {
                    let untouched = state
                        .files
                        .get(&path)
                        .is_none_or(|file| !file.info.values().any(|info| info.session == session));
                    if untouched && let Some(baselines) = state.turn_baselines.get_mut(&session) {
                        Arc::make_mut(baselines)
                            .follow_person_edit(&self.ledger, &path)
                            .log_err();
                    }
                }
            }
            match state.files.get_mut(&path) {
                Some(file) if file.layers.current() != content => {
                    match origin {
                        Origin::Human => file.layers.human_edit(content),
                        _ => file.layers.external_edit(content),
                    }
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.save(&path);
            self.emit_changed(vec![path], cx);
        }
    }

    fn save(&self, path: &Path) {
        let state = self.state.borrow();
        if let Some(file) = state.files.get(path) {
            self.writes
                .unbounded_send(LedgerWrite::SaveFile(
                    path.to_path_buf(),
                    file.layers.clone(),
                ))
                .log_err();
        }
    }

    fn emit_changed(&self, paths: Vec<PathBuf>, cx: &mut Context<AgentChangeTracker>) {
        let paths = paths
            .iter()
            .filter_map(|path| self.resolver.project_path(path, cx))
            .collect();
        cx.emit(ChangeEvent::HunksChanged { paths });
        cx.notify();
    }

    /// Where each hunk lives: file, layer, position among the layer's hunks.
    fn locate(&self, ids: &[HunkId]) -> Result<Vec<(PathBuf, LayerId, usize)>> {
        let state = self.state.borrow();
        let mut found = Vec::with_capacity(ids.len());
        for id in ids {
            ensure!(
                !found.iter().any(|(_, _, _, seen)| seen == id),
                "hunk {id:?} given twice"
            );
            let place = state
                .files
                .iter()
                .find_map(|(path, file)| {
                    file.layers.layers().iter().find_map(|layer| {
                        hunk_ids(&layer.review, layer.id)
                            .into_iter()
                            .position(|candidate| candidate == *id)
                            .map(|index| (path.clone(), layer.id, index))
                    })
                })
                .ok_or_else(|| anyhow!("hunk {id:?} no longer exists"))?;
            found.push((place.0, place.1, place.2, *id));
        }
        Ok(found
            .into_iter()
            .map(|(path, layer, index, _)| (path, layer, index))
            .collect())
    }

    fn check_epoch(&self, epoch: ReviewEpoch, places: &[(PathBuf, LayerId, usize)]) -> Result<()> {
        let state = self.state.borrow();
        let session = state
            .epochs
            .get(&epoch)
            .ok_or_else(|| anyhow!("unknown review epoch"))?;
        for (path, layer, _) in places {
            let owner = state
                .files
                .get(path)
                .and_then(|file| file.info.get(layer))
                .map(|info| &info.session);
            ensure!(owner == Some(session), "epoch belongs to another session");
        }
        Ok(())
    }

    /// Apply a decision to copies of the affected files, so a failure part way changes nothing.
    fn plan(
        &self,
        places: &[(PathBuf, LayerId, usize)],
        mut decide: impl FnMut(&mut FileLayers, LayerId, &[usize]) -> Result<FileDecision>,
    ) -> Result<Vec<(PathBuf, FileDecision)>> {
        let mut groups: BTreeMap<(PathBuf, LayerId), Vec<usize>> = BTreeMap::new();
        for (path, layer, index) in places {
            groups
                .entry((path.clone(), *layer))
                .or_default()
                .push(*index);
        }
        let state = self.state.borrow();
        let mut planned: BTreeMap<PathBuf, (FileLayers, FileLayers)> = BTreeMap::new();
        for ((path, layer), indices) in groups {
            let file = state
                .files
                .get(&path)
                .ok_or_else(|| anyhow!("{} is not tracked", path.display()))?;
            let entry = planned
                .entry(path)
                .or_insert_with(|| (file.layers.clone(), file.layers.clone()));
            decide(&mut entry.1, layer, &indices)?;
        }
        Ok(planned
            .into_iter()
            .map(|(path, (before, after))| (path, FileDecision { before, after }))
            .collect())
    }

    fn ensure_rejectable(&self, places: &[(PathBuf, LayerId, usize)]) -> Result<()> {
        let state = self.state.borrow();
        for (path, layer, _) in places {
            let source = state
                .files
                .get(path)
                .and_then(|file| file.info.get(layer))
                .map(|info| info.source);
            if source == Some(BaselineSource::Unavailable) {
                bail!(
                    "{} has no recorded baseline, so its changes cannot be rejected",
                    path.display()
                );
            }
        }
        Ok(())
    }

    /// Write every file whose text a decision changes, then commit the decision. Files are only
    /// overwritten while they still hold what the tracker last saw.
    fn apply(
        &self,
        epoch: Option<ReviewEpoch>,
        files: Vec<(PathBuf, FileDecision)>,
        undo_of: Option<DecisionId>,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>> {
        let writes: Vec<(PathBuf, String, Option<String>)> = {
            let state = self.state.borrow();
            files
                .iter()
                .filter(|(_, decision)| decision.before.current() != decision.after.current())
                .map(|(path, decision)| {
                    let delete = state.files.get(path).is_some_and(|file| {
                        decision.after.current().is_empty()
                            && decision.after.layers().iter().all(|layer| {
                                file.info.get(&layer.id).is_some_and(|info| info.created)
                                    && layer.review.baseline().is_empty()
                            })
                    });
                    (
                        path.clone(),
                        decision.before.current().to_owned(),
                        (!delete).then(|| decision.after.current().to_owned()),
                    )
                })
                .collect()
        };
        let state = self.state.clone();
        let writes_queue = self.writes.clone();
        let resolver = self.resolver.clone();
        cx.spawn(async move |this, cx| {
            cx.background_spawn(write_files(writes)).await?;
            let id = {
                let mut state = state.borrow_mut();
                for (path, decision) in &files {
                    let unchanged = state
                        .files
                        .get(path)
                        .is_some_and(|file| file.layers == decision.before);
                    ensure!(
                        unchanged,
                        "{} changed while the decision was being written",
                        path.display()
                    );
                }
                for (path, decision) in &files {
                    if let Some(file) = state.files.get_mut(path) {
                        file.layers = decision.after.clone();
                    }
                }
                let id = match (undo_of, epoch) {
                    (Some(id), _) => {
                        if let Some(decision) = state.decisions.get_mut(&id) {
                            decision.undone = true;
                        }
                        id
                    }
                    (None, Some(epoch)) => {
                        let id = DecisionId(state.next_decision);
                        state.next_decision += 1;
                        state.decisions.insert(
                            id,
                            Decision {
                                epoch,
                                files: files.clone(),
                                undone: false,
                            },
                        );
                        state.decision_order.push(id);
                        id
                    }
                    (None, None) => return Err(anyhow!("a decision needs an epoch")),
                };
                for (path, _) in &files {
                    if let Some(file) = state.files.get(path) {
                        writes_queue
                            .unbounded_send(LedgerWrite::SaveFile(
                                path.clone(),
                                file.layers.clone(),
                            ))
                            .log_err();
                    }
                }
                id
            };
            this.update(cx, |_, cx| {
                let paths = files
                    .iter()
                    .filter_map(|(path, _)| resolver.project_path(path, cx))
                    .collect();
                cx.emit(ChangeEvent::DecisionApplied { id });
                cx.emit(ChangeEvent::HunksChanged { paths });
                cx.notify();
            })?;
            Ok(id)
        })
    }

    fn undo_files(&self, id: DecisionId) -> Result<Vec<(PathBuf, FileDecision)>> {
        let state = self.state.borrow();
        let decision = state
            .decisions
            .get(&id)
            .ok_or_else(|| anyhow!("unknown decision"))?;
        ensure!(!decision.undone, "decision already undone");
        for (path, file_decision) in &decision.files {
            let current = state
                .files
                .get(path)
                .map(|file| &file.layers)
                .ok_or_else(|| anyhow!("{} is no longer tracked", path.display()))?;
            ensure!(
                *current == file_decision.after,
                "{} changed after the decision; undo would discard those changes",
                path.display()
            );
        }
        // Swap before and after so `apply` writes the "before" text over the "after" text.
        Ok(decision
            .files
            .iter()
            .map(|(path, file_decision)| {
                (
                    path.clone(),
                    FileDecision {
                        before: file_decision.after.clone(),
                        after: file_decision.before.clone(),
                    },
                )
            })
            .collect())
    }

    fn agent_hunk(
        &self,
        path: &Path,
        file: &TrackedFile,
        layer: LayerId,
        cx: &App,
    ) -> Vec<AgentHunk> {
        let Some(info) = file.info.get(&layer) else {
            return Vec::new();
        };
        let Some(review) = file.layers.review(layer) else {
            return Vec::new();
        };
        let Some(project_path) = self.resolver.project_path(path, cx) else {
            return Vec::new();
        };
        let buffer = self
            .resolver
            .buffer(path, cx)
            .filter(|buffer| buffer.text() == review.current());
        let partial = self.state.borrow().partial.contains(&info.session);
        review
            .hunks()
            .into_iter()
            .zip(hunk_ids(review, layer))
            .map(|(hunk, id)| {
                let status = match hunk.status {
                    ReviewStatus::Pending => HunkStatus::Pending,
                    ReviewStatus::Conflicted(Origin::OtherSession(other)) => {
                        match file.info.get(&other) {
                            Some(other) => HunkStatus::Conflicted {
                                by: ConflictSource::Session(other.session.clone()),
                            },
                            None => HunkStatus::Conflicted {
                                by: ConflictSource::External,
                            },
                        }
                    }
                    ReviewStatus::Conflicted(Origin::External) => HunkStatus::Conflicted {
                        by: ConflictSource::External,
                    },
                    ReviewStatus::Conflicted(_) => HunkStatus::Conflicted {
                        by: ConflictSource::Human,
                    },
                };
                let current_range = match &buffer {
                    Some(buffer) => {
                        let start = buffer
                            .clip_point(Point::new(hunk.current_lines.start as u32, 0), Bias::Left);
                        let end = buffer
                            .clip_point(Point::new(hunk.current_lines.end as u32, 0), Bias::Left);
                        buffer.anchor_before(start)..buffer.anchor_after(end)
                    }
                    None => text::Anchor::min_min_range_for_buffer(unopened_buffer()),
                };
                AgentHunk {
                    id,
                    session: info.session.clone(),
                    path: project_path.clone(),
                    status,
                    baseline_range: Point::new(hunk.base_lines.start as u32, 0)
                        ..Point::new(hunk.base_lines.end as u32, 0),
                    current_range,
                    additions: hunk.current_lines.len() as u32,
                    deletions: hunk.base_lines.len() as u32,
                    baseline_source: info.source,
                    partial,
                }
            })
            .collect()
    }

    fn session_summary(&self, session: &SessionKey, cx: &App) -> ChangeEvent {
        let state = self.state.borrow();
        let mut pending = 0;
        let mut files = 0;
        for (path, file) in &state.files {
            let in_file: usize = file
                .info
                .iter()
                .filter(|(_, info)| info.session == *session)
                .map(|(layer, _)| {
                    file.layers
                        .hunks(*layer)
                        .iter()
                        .filter(|hunk| hunk.status == ReviewStatus::Pending)
                        .count()
                })
                .sum();
            if in_file > 0 && self.resolver.project_path(path, cx).is_some() {
                pending += in_file;
                files += 1;
            }
        }
        ChangeEvent::SessionSummary {
            session: session.clone(),
            pending,
            files,
        }
    }
}

impl ChangeTrackerBackend for DiskBackend {
    fn begin_turn(
        &self,
        session: SessionKey,
        worktrees: &[Arc<Path>],
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<TurnId>> {
        let ledger = self.ledger.clone();
        let worktrees = worktrees.to_vec();
        let stored = StoredSession {
            id: session_id(&session),
            provider: session.provider.0.to_string(),
            label: session.label.to_string(),
            started_at: unix_now(),
            ended_at: None,
            end_status: None,
        };
        let state = self.state.clone();
        cx.spawn(async move |_, cx| {
            let (ledger_turn, baselines) = cx
                .background_spawn(async move {
                    ledger.record_session(&stored)?;
                    let turn = ledger.begin_turn(&stored.id, unix_now())?;
                    let baselines = TurnBaselines::capture(&ledger, &worktrees).await?;
                    anyhow::Ok((turn, baselines))
                })
                .await?;
            if baselines.over_budget {
                log::warn!(
                    "agent session {}: shadow copies passed their size limit; some files have no baseline",
                    session.label
                );
            }
            let mut state = state.borrow_mut();
            let id = TurnId(state.next_turn);
            state.next_turn += 1;
            state.turns.insert(id, (session.clone(), ledger_turn));
            state.partial.remove(&session);
            state.turn_baselines.insert(session, Arc::new(baselines));
            Ok(id)
        })
    }

    fn capture_baseline(
        &self,
        session: &SessionKey,
        path: &Path,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<BaselineSource>> {
        let path = normalize(path);
        {
            let state = self.state.borrow();
            if let Some(capture) = state.captures.get(&(session.clone(), path.clone())) {
                return Task::ready(Ok(capture.source));
            }
            if let Some(info) = state
                .files
                .get(&path)
                .and_then(|file| file.info.values().find(|info| info.session == *session))
            {
                return Task::ready(Ok(info.source));
            }
        }
        let ledger = self.ledger.clone();
        let state = self.state.clone();
        let session = session.clone();
        let session_name = session_id(&session);
        cx.spawn(async move |_, cx| {
            let captured_path = path.clone();
            let (layer, baseline) = cx
                .background_spawn(async move {
                    let baseline = read_text(&captured_path)?;
                    let layer = ledger.add_layer(
                        &session_name,
                        &captured_path,
                        Some(baseline.as_deref().unwrap_or_default().as_bytes()),
                        BaselineSource::PreWrite,
                        baseline.is_none(),
                    )?;
                    anyhow::Ok((layer, baseline))
                })
                .await?;
            state.borrow_mut().captures.insert(
                (session, path),
                Capture {
                    layer,
                    created: baseline.is_none(),
                    baseline: Some(baseline.unwrap_or_default()),
                    source: BaselineSource::PreWrite,
                },
            );
            Ok(BaselineSource::PreWrite)
        })
    }

    fn record_agent_write(
        &self,
        session: &SessionKey,
        path: &Path,
        _tool_use_id: Option<&str>,
        cx: &mut Context<AgentChangeTracker>,
    ) {
        let path = normalize(path);
        let session = session.clone();
        let ledger = self.ledger.clone();
        let state = self.state.clone();
        let writes = self.writes.clone();
        let resolver = self.resolver.clone();
        let previous = self.last_agent_write.borrow().clone();
        let task = cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let (capture, has_layer, baselines, tracked_current) = {
                let mut state = state.borrow_mut();
                let capture = state.captures.remove(&(session.clone(), path.clone()));
                let tracked_current = state
                    .files
                    .get(&path)
                    .map(|file| file.layers.current().to_owned());
                let has_layer = state.files.get(&path).is_some_and(|file| {
                    file.layers.layers().iter().any(|layer| {
                        file.info
                            .get(&layer.id)
                            .is_some_and(|info| info.session == session)
                    })
                });
                (
                    capture,
                    has_layer,
                    state.turn_baselines.get(&session).cloned(),
                    tracked_current,
                )
            };
            let session_name = session_id(&session);
            let written_path = path.clone();
            let (written, capture) = cx
                .background_spawn(async move {
                    let written = read_text(&written_path)?.unwrap_or_default();
                    let capture = match capture {
                        Some(capture) => Some(capture),
                        None if has_layer => None,
                        None => {
                            let fallback = match (tracked_current, baselines) {
                                // Another session already wrote this file. This session's B is
                                // the text the tracker holds, pending changes included (02a §1.5).
                                (Some(current), _) => crate::baseline::Fallback {
                                    source: BaselineSource::Shadow,
                                    text: Some(current),
                                    created: false,
                                },
                                (None, Some(baselines)) => {
                                    baselines.fallback(&ledger, &written_path).await?
                                }
                                (None, None) => crate::baseline::Fallback {
                                    source: BaselineSource::Unavailable,
                                    text: None,
                                    created: false,
                                },
                            };
                            let layer = ledger.add_layer(
                                &session_name,
                                &written_path,
                                fallback.text.as_deref().map(str::as_bytes),
                                fallback.source,
                                fallback.created,
                            )?;
                            Some(Capture {
                                layer,
                                baseline: fallback.text,
                                source: fallback.source,
                                created: fallback.created,
                            })
                        }
                    };
                    anyhow::Ok((written, capture))
                })
                .await?;
            {
                let mut state = state.borrow_mut();
                let file = match state.files.entry(path.clone()) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let start = capture
                            .as_ref()
                            .and_then(|capture| capture.baseline.clone())
                            .unwrap_or_default();
                        entry.insert(TrackedFile {
                            layers: FileLayers::new(start),
                            info: HashMap::default(),
                        })
                    }
                };
                let existing = file
                    .layers
                    .layers()
                    .iter()
                    .map(|layer| layer.id)
                    .find(|layer| {
                        file.info
                            .get(layer)
                            .is_some_and(|info| info.session == session)
                    });
                let layer = match (existing, capture) {
                    (Some(layer), _) => layer,
                    (None, Some(capture)) => {
                        // B is what the file held right before this session's first write. If
                        // the tracker last saw something else, that change came from outside.
                        if let Some(baseline) = &capture.baseline
                            && file.layers.current() != baseline
                        {
                            file.layers.external_edit(baseline.clone());
                        }
                        file.info.insert(
                            capture.layer,
                            LayerInfo {
                                session: session.clone(),
                                source: capture.source,
                                created: capture.created,
                            },
                        );
                        capture.layer
                    }
                    (None, None) => bail!("session has no layer for {}", path.display()),
                };
                file.layers.agent_write(layer, written);
                writes
                    .unbounded_send(LedgerWrite::SaveFile(path.clone(), file.layers.clone()))
                    .log_err();
            }
            this.update(cx, |_, cx| {
                if let Some(project_path) = resolver.project_path(&path, cx) {
                    cx.emit(ChangeEvent::WriteObserved {
                        path: project_path.clone(),
                        session: session.clone(),
                        at: Instant::now(),
                    });
                    cx.emit(ChangeEvent::HunksChanged {
                        paths: vec![project_path],
                    });
                }
                cx.notify();
            })?;
            anyhow::Ok(())
        });
        let task = cx.spawn(async move |_, _| {
            task.await.log_err();
        });
        self.last_agent_write.replace(Some(task.shared()));
    }

    fn end_turn(&self, turn: TurnId, end: TurnEnd, cx: &mut Context<AgentChangeTracker>) {
        let Some((session, ledger_turn)) = self.state.borrow_mut().turns.remove(&turn) else {
            return;
        };
        let status = match end {
            TurnEnd::Done => "done",
            TurnEnd::Interrupted | TurnEnd::Crashed { .. } => "partial",
        };
        {
            let mut state = self.state.borrow_mut();
            if status == "partial" {
                state.partial.insert(session.clone());
            }
            state.turn_baselines.remove(&session);
            state
                .captures
                .retain(|(captured_session, _), _| *captured_session != session);
        }
        self.writes
            .unbounded_send(LedgerWrite::EndTurn {
                turn: ledger_turn,
                session: session_id(&session),
                status,
            })
            .log_err();
        let summary = self.session_summary(&session, cx);
        cx.emit(summary);
        cx.notify();
    }

    fn hunks(&self, filter: HunkFilter, cx: &App) -> Vec<AgentHunk> {
        let state = self.state.borrow();
        let mut hunks = Vec::new();
        for (path, file) in &state.files {
            for layer in file.layers.layers() {
                hunks.extend(self.agent_hunk(path, file, layer.id, cx));
            }
        }
        hunks
            .into_iter()
            .filter(|hunk| match &filter {
                HunkFilter::Session(session) => hunk.session == *session,
                HunkFilter::Path(path) => hunk.path == *path,
                HunkFilter::Project => true,
                HunkFilter::PendingOnly => matches!(hunk.status, HunkStatus::Pending),
            })
            .collect()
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
        ensure!(!ids.is_empty(), "no hunks given");
        let places = self.locate(ids)?;
        self.check_epoch(epoch, &places)?;
        let files = self.plan(&places, |layers, layer, indices| {
            layers.accept(layer, indices)
        })?;
        // Accept never changes a file's text, so it needs no disk write and completes now.
        let id = {
            let mut state = self.state.borrow_mut();
            for (path, decision) in &files {
                if let Some(file) = state.files.get_mut(path) {
                    file.layers = decision.after.clone();
                }
            }
            let id = DecisionId(state.next_decision);
            state.next_decision += 1;
            state.decisions.insert(
                id,
                Decision {
                    epoch,
                    files: files.clone(),
                    undone: false,
                },
            );
            state.decision_order.push(id);
            id
        };
        for (path, _) in &files {
            self.save(path);
        }
        cx.emit(ChangeEvent::DecisionApplied { id });
        self.emit_changed(files.into_iter().map(|(path, _)| path).collect(), cx);
        Ok(id)
    }

    fn reject(
        &self,
        epoch: ReviewEpoch,
        ids: &[HunkId],
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>> {
        let planned = (|| {
            ensure!(!ids.is_empty(), "no hunks given");
            let places = self.locate(ids)?;
            self.check_epoch(epoch, &places)?;
            self.ensure_rejectable(&places)?;
            self.plan(&places, |layers, layer, indices| {
                layers.reject(layer, indices)
            })
        })();
        match planned {
            Ok(files) => self.apply(Some(epoch), files, None, cx),
            Err(error) => Task::ready(Err(error)),
        }
    }

    fn resolve(
        &self,
        epoch: ReviewEpoch,
        id: HunkId,
        how: Resolution,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>> {
        let planned = (|| {
            let places = self.locate(&[id])?;
            self.check_epoch(epoch, &places)?;
            if matches!(how, Resolution::RestoreBaseline) {
                self.ensure_rejectable(&places)?;
            }
            self.plan(&places, |layers, layer, indices| {
                let index = indices.first().copied().context("no hunk given")?;
                layers.resolve(layer, index, how)
            })
        })();
        match planned {
            Ok(files) => self.apply(Some(epoch), files, None, cx),
            Err(error) => Task::ready(Err(error)),
        }
    }

    fn undo(&self, id: DecisionId, cx: &mut Context<AgentChangeTracker>) -> Task<Result<()>> {
        match self.undo_files(id) {
            Ok(files) => {
                let task = self.apply(None, files, Some(id), cx);
                cx.background_spawn(async move { task.await.map(|_| ()) })
            }
            Err(error) => Task::ready(Err(error)),
        }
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
        let Some(id) = id else {
            return Task::ready(Ok(None));
        };
        let task = self.undo(id, cx);
        cx.background_spawn(async move { task.await.map(|()| Some(id)) })
    }
}

/// Stable while the hunk's text is unchanged, even when lines above it move, so an id read
/// from [`ChangeTrackerBackend::hunks`] still names the same change a moment later.
fn hunk_ids(review: &crate::review::FileReview, layer: LayerId) -> Vec<HunkId> {
    let base = crate::review::lines(review.baseline());
    let current = crate::review::lines(review.current());
    let mut seen: HashMap<u64, u64> = HashMap::default();
    review
        .hunks()
        .into_iter()
        .map(|hunk| {
            let mut hasher = std::hash::DefaultHasher::new();
            layer.hash(&mut hasher);
            base.get(hunk.base_lines.clone()).hash(&mut hasher);
            current.get(hunk.current_lines).hash(&mut hasher);
            let content = hasher.finish();
            let occurrence = seen.entry(content).or_default();
            let mut hasher = std::hash::DefaultHasher::new();
            content.hash(&mut hasher);
            occurrence.hash(&mut hasher);
            *occurrence += 1;
            HunkId(hasher.finish())
        })
        .collect()
}

async fn write_files(writes: Vec<(PathBuf, String, Option<String>)>) -> Result<()> {
    let mut done: Vec<(PathBuf, String)> = Vec::new();
    for (path, expected, content) in writes {
        let result = (|| {
            let on_disk = read_text(&path)?.unwrap_or_default();
            ensure!(
                on_disk == expected,
                "{} changed on disk since the tracker last read it",
                path.display()
            );
            match &content {
                Some(content) => write_preserving_permissions(&path, content.as_bytes()),
                None => std::fs::remove_file(&path)
                    .with_context(|| format!("deleting {}", path.display())),
            }
        })();
        if let Err(error) = result {
            // Put back what this decision already wrote, so no file is left half decided.
            for (written, original) in done.into_iter().rev() {
                write_preserving_permissions(&written, original.as_bytes()).log_err();
            }
            return Err(error);
        }
        done.push((path, expected));
    }
    Ok(())
}

fn write_preserving_permissions(path: &Path, content: &[u8]) -> Result<()> {
    let permissions = std::fs::metadata(path)
        .ok()
        .map(|metadata| metadata.permissions());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::ledger::write_atomically(path, content)?;
    if let Some(permissions) = permissions {
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn read_text(path: &Path) -> Result<Option<String>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            Ok(Some(String::from_utf8(bytes).with_context(|| {
                format!("{} is not text", path.display())
            })?))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Resolve symlinks in the directory part, so `/var/…` and `/private/var/…` name one file. The
/// file itself may not exist yet.
fn normalize(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => parent
            .canonicalize()
            .map(|parent| parent.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

fn session_id(session: &SessionKey) -> String {
    format!("{}/{}", session.provider.0, session.session_id)
}

fn session_key(session: &StoredSession) -> SessionKey {
    let session_id = session
        .id
        .strip_prefix(&format!("{}/", session.provider))
        .unwrap_or(&session.id);
    SessionKey {
        session_id: session_id.to_owned().into(),
        provider: agent_spi::AgentProfileId(session.provider.clone().into()),
        label: session.label.clone().into(),
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}
