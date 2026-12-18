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
    ConflictSource, DecisionId, HunkFilter, HunkId, HunkStatus, HunkText, KeptFileIssue,
    Resolution, ReviewEpoch, SessionKey, TurnEnd, TurnId,
    baseline::TurnBaselines,
    layers::{FileDecision, FileLayers},
    ledger::{Ledger, LedgerSnapshot, StoredSession, crash_point},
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
    /// The files this decision displaced, kept instead of unlinked.
    kept: Vec<(PathBuf, Kept)>,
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
    next_save: u64,
}

impl State {
    /// Save the files to the ledger now, in one transaction, so a decision can report a failed
    /// save to its caller. Blocks on the ledger's sync; decisions are rare and must not claim
    /// success unsaved.
    fn save_now(&mut self, saver: &Saver, paths: &[&PathBuf]) -> Result<()> {
        let mut saves = Vec::with_capacity(paths.len());
        for path in paths {
            let generation = self.next_save;
            self.next_save += 1;
            if let Some(file) = self.files.get(*path) {
                saves.push((generation, path.as_path(), &file.layers));
            }
        }
        saver.save(&saves)
    }

    /// Refuse a decision on a file whose last save failed, unless saving it again works now: the
    /// ledger must hold the state a decision starts from, or a restart would lose it.
    fn ensure_saved(&mut self, saver: &Saver, paths: &[&PathBuf]) -> Result<()> {
        for path in paths {
            if let Some(failure) = saver.failure(path) {
                self.save_now(saver, &[path]).with_context(|| {
                    format!(
                        "the review of {} could not be saved to the ledger ({failure}); \
                         decisions on it wait until it can be saved",
                        path.display()
                    )
                })?;
            }
        }
        Ok(())
    }

    /// Move the files to the decision's result, save them, and record the decision (or mark the
    /// undone one), all or nothing: when the save fails, nothing changes and the error returns.
    fn commit(
        &mut self,
        saver: &Saver,
        epoch: Option<ReviewEpoch>,
        files: &[(PathBuf, FileDecision)],
        kept: Vec<(PathBuf, Kept)>,
        undo_of: Option<DecisionId>,
    ) -> Result<DecisionId> {
        for (path, decision) in files {
            let unchanged = self
                .files
                .get(path)
                .is_some_and(|file| file.layers == decision.before);
            ensure!(
                unchanged,
                "{} changed while the decision was being written",
                path.display()
            );
        }
        ensure!(
            undo_of.is_some() || epoch.is_some(),
            "a decision needs an epoch"
        );
        let paths: Vec<&PathBuf> = files.iter().map(|(path, _)| path).collect();
        self.ensure_saved(saver, &paths)?;
        for (path, decision) in files {
            if let Some(file) = self.files.get_mut(path) {
                file.layers = decision.after.clone();
            }
        }
        // One transaction: when it fails, the ledger still holds every file as it was before.
        if let Err(error) = self.save_now(saver, &paths) {
            for (path, decision) in files {
                if let Some(file) = self.files.get_mut(path) {
                    file.layers = decision.before.clone();
                }
            }
            return Err(error);
        }
        Ok(match (undo_of, epoch) {
            (Some(id), _) => {
                if let Some(decision) = self.decisions.get_mut(&id) {
                    decision.undone = true;
                }
                id
            }
            (None, Some(epoch)) => {
                let id = DecisionId(self.next_decision);
                self.next_decision += 1;
                self.decisions.insert(
                    id,
                    Decision {
                        epoch,
                        files: files.to_vec(),
                        kept,
                        undone: false,
                    },
                );
                self.decision_order.push(id);
                id
            }
            (None, None) => bail!("a decision needs an epoch"),
        })
    }

    /// Queue a save of the file; the receiver gets its outcome.
    fn queue_save(
        &mut self,
        writes: &mpsc::UnboundedSender<LedgerWrite>,
        path: &Path,
    ) -> oneshot::Receiver<Result<()>> {
        let generation = self.next_save;
        self.next_save += 1;
        let (done, outcome) = oneshot::channel();
        if let Some(file) = self.files.get(path) {
            writes
                .unbounded_send(LedgerWrite::SaveFile {
                    generation,
                    path: path.to_path_buf(),
                    layers: file.layers.clone(),
                    done,
                })
                .log_err();
        }
        outcome
    }
}

/// Saves files to the ledger, newest generation wins: a save queued for an agent write never
/// lands over a later save that a decision made directly. Remembers files whose latest save
/// failed, so decisions on them are refused until a save works again.
pub(crate) struct Saver {
    ledger: Arc<Ledger>,
    applied: parking_lot::Mutex<HashMap<PathBuf, u64>>,
    failed: parking_lot::Mutex<HashMap<PathBuf, (u64, String)>>,
}

impl Saver {
    fn save(&self, saves: &[(u64, &Path, &FileLayers)]) -> Result<()> {
        let mut applied = self.applied.lock();
        let newer: Vec<_> = saves
            .iter()
            .filter(|(generation, path, _)| {
                applied.get(*path).is_none_or(|saved| *saved < *generation)
            })
            .collect();
        if newer.is_empty() {
            return Ok(());
        }
        let files: Vec<(&Path, &FileLayers)> = newer
            .iter()
            .map(|(_, path, layers)| (*path, *layers))
            .collect();
        let mut failed = self.failed.lock();
        if let Err(error) = self.ledger.save_files(&files) {
            for (generation, path, _) in &newer {
                let newest_failure = failed
                    .get(*path)
                    .is_none_or(|(failed_generation, _)| failed_generation < generation);
                if newest_failure {
                    failed.insert(path.to_path_buf(), (*generation, format!("{error:#}")));
                }
            }
            return Err(error);
        }
        for (generation, path, _) in newer {
            applied.insert(path.to_path_buf(), *generation);
            // An older save failing after this one landed is harmless; a newer failure stays.
            if failed
                .get(*path)
                .is_some_and(|(failed_generation, _)| failed_generation <= generation)
            {
                failed.remove(*path);
            }
        }
        Ok(())
    }

    fn failure(&self, path: &Path) -> Option<String> {
        self.failed.lock().get(path).map(|(_, error)| error.clone())
    }
}

enum LedgerWrite {
    SaveFile {
        generation: u64,
        path: PathBuf,
        layers: FileLayers,
        done: oneshot::Sender<Result<()>>,
    },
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
    pub(crate) ledger: Arc<Ledger>,
    pub(crate) saver: Arc<Saver>,
    resolver: Rc<dyn PathResolver>,
    state: Rc<RefCell<State>>,
    writes: mpsc::UnboundedSender<LedgerWrite>,
    /// The latest recorded agent write. Each one waits for the one before, so two writes to a
    /// file are never applied out of order.
    last_agent_write: RefCell<Option<Shared<Task<()>>>>,
    /// Lets tests write a file while a decision is being written to it.
    pub(crate) write_hooks: RefCell<Arc<WriteHooks>>,
    /// Where garbage collection sends expired kept files; tests swap the system trash out.
    pub(crate) trash: Arc<dyn Fn(&Path) -> Result<()> + Send + Sync>,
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

        let saver = Arc::new(Saver {
            ledger: ledger.clone(),
            applied: parking_lot::Mutex::new(HashMap::default()),
            failed: parking_lot::Mutex::new(HashMap::default()),
        });
        let (writes, mut queue) = mpsc::unbounded();
        let writer = cx.background_spawn({
            let ledger = ledger.clone();
            let saver = saver.clone();
            async move {
                // One writer, in order: a later save of a file must never land before an
                // earlier one.
                while let Some(write) = queue.next().await {
                    match write {
                        LedgerWrite::SaveFile {
                            generation,
                            path,
                            layers,
                            done,
                        } => {
                            // The saver remembers a failure, which blocks decisions on the file;
                            // the sender reports it to the person.
                            let saved = saver.save(&[(generation, &path, &layers)]);
                            if let Err(error) = &saved {
                                log::error!("{error:#}");
                            }
                            done.send(saved).ok();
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
            saver,
            resolver,
            state: Rc::new(RefCell::new(state)),
            writes,
            last_agent_write: RefCell::new(None),
            write_hooks: RefCell::new(Arc::new(WriteHooks::default())),
            trash: Arc::new(crate::ledger::move_to_trash),
            _writer: writer,
        };
        let paths: Vec<PathBuf> = backend.state.borrow().files.keys().cloned().collect();
        for path in paths {
            // No tracker listens yet; a failure here still blocks decisions on the file.
            drop(
                backend
                    .state
                    .borrow_mut()
                    .queue_save(&backend.writes, &path),
            );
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
    /// Clean the ledger up (Q11) and tell the person about kept files that hold text written
    /// after a decision, which are never removed automatically.
    pub fn collect_garbage(
        &self,
        now: i64,
        keep_for_seconds: i64,
        max_blob_bytes: u64,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<crate::ledger::Collected>> {
        let ledger = self.ledger.clone();
        let resolver = self.resolver.clone();
        let trash = self.trash.clone();
        cx.spawn(async move |this, cx| {
            let collected = cx
                .background_spawn(async move {
                    ledger.collect_garbage(now, keep_for_seconds, max_blob_bytes, &*trash)
                })
                .await?;
            this.update(cx, |_, cx| {
                for (abs_path, kept_path, issue) in &collected.needs_attention {
                    cx.emit(ChangeEvent::KeptFileNeedsAttention {
                        path: resolver.project_path(abs_path, cx),
                        kept_path: kept_path.clone(),
                        issue: issue.clone(),
                    });
                }
            })?;
            Ok(collected)
        })
    }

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
            self.save(&path, cx);
            self.emit_changed(vec![path], cx);
        }
    }

    /// Save the file in the background and tell the person if that fails.
    fn save(&self, path: &Path, cx: &mut Context<AgentChangeTracker>) {
        let outcome = self.state.borrow_mut().queue_save(&self.writes, path);
        let resolver = self.resolver.clone();
        let path = path.to_path_buf();
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = outcome.await {
                this.update(cx, |_, cx| {
                    report_save_failure(resolver.as_ref(), &path, &error, cx)
                })?;
            }
            anyhow::Ok(())
        })
        .detach();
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
        kind: &'static str,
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
        {
            let paths: Vec<&PathBuf> = files.iter().map(|(path, _)| path).collect();
            if let Err(error) = self.state.borrow_mut().ensure_saved(&self.saver, &paths) {
                return Task::ready(Err(error));
            }
        }
        let (session, epoch_number) = {
            let state = self.state.borrow();
            let epoch = epoch.or_else(|| {
                undo_of.and_then(|id| state.decisions.get(&id).map(|decision| decision.epoch))
            });
            let session = epoch
                .and_then(|epoch| state.epochs.get(&epoch))
                .map(session_id)
                .unwrap_or_default();
            (session, epoch.map(|epoch| epoch.0).unwrap_or(0))
        };
        let keeper = Arc::new(Keeper::new(self.ledger.kept_directory(&session)));
        let state = self.state.clone();
        let saver = self.saver.clone();
        let ledger = self.ledger.clone();
        let resolver = self.resolver.clone();
        let hooks = self.write_hooks.borrow().clone();
        cx.spawn(async move |this, cx| {
            let files_for_record = files.clone();
            let (decision_row, written, result) = cx
                .background_spawn({
                    let keeper = keeper.clone();
                    let ledger = ledger.clone();
                    async move {
                        // Durable before the swap, so a kill while the new text is being put in
                        // place can still be finished or dropped from these two snapshots.
                        let decision_row =
                            ledger.begin_applying(epoch_number, kind, &files_for_record)?;
                        let (written, result) = write_files(writes, &hooks, &keeper).await;
                        if result.is_ok() {
                            let point = match kind {
                                "undo" => "undo",
                                "reject" => "reject",
                                _ => "",
                            };
                            if !point.is_empty() {
                                crash_point(point);
                            }
                        }
                        anyhow::Ok((decision_row, written, result))
                    }
                })
                .await?;
            let unrecorded = record_kept_files(&ledger, &session, &written.kept);
            this.update(cx, |_, cx| {
                report_kept_files(resolver.as_ref(), &written.kept, &unrecorded, cx)
            })?;
            if let Err(error) = result {
                ledger.cancel_decision(decision_row).log_err();
                return Err(error);
            }
            let committed =
                state
                    .borrow_mut()
                    .commit(&saver, epoch, &files, written.kept.clone(), undo_of);
            let id = match committed {
                Ok(id) => {
                    if let Err(error) = ledger.finish_decision(decision_row) {
                        log::error!("marking decision {decision_row} applied failed: {error:#}");
                    }
                    id
                }
                Err(error) => {
                    // The decision is not recorded, so its text must not stay on disk either.
                    // Leave the applying row if the reverse fails: reopening compares the file
                    // with the snapshots and finishes or drops it.
                    let reverse = reverse_writes(written.written);
                    let (reversed, result) = cx
                        .background_spawn(async move {
                            write_files(reverse, &WriteHooks::default(), &keeper).await
                        })
                        .await;
                    let unrecorded = record_kept_files(&ledger, &session, &reversed.kept);
                    this.update(cx, |_, cx| {
                        report_kept_files(resolver.as_ref(), &reversed.kept, &unrecorded, cx)
                    })?;
                    if result.is_ok() {
                        ledger.cancel_decision(decision_row).log_err();
                    }
                    result
                        .context("undoing the disk writes of a decision that could not be saved")
                        .log_err();
                    return Err(error);
                }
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
        // Swap before and after so `apply` writes the "before" text over the "after" text. Where
        // the kept copy of a displaced file grew after the decision read it, something wrote to
        // it through an old descriptor: bring that text back as the person's edit.
        Ok(decision
            .files
            .iter()
            .map(|(path, file_decision)| {
                let mut after = file_decision.before.clone();
                let grown = decision
                    .kept
                    .iter()
                    .find(|(kept_path, _)| kept_path == path)
                    .and_then(|(_, kept)| {
                        read_text(&kept.path)
                            .log_err()
                            .flatten()
                            .filter(|text| *text != kept.read)
                    });
                if let Some(text) = grown {
                    after.human_edit(text);
                }
                (
                    path.clone(),
                    FileDecision {
                        before: file_decision.after.clone(),
                        after,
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
            let (saved, changed_row) = {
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
                let changed_row = last_changed_row(file.layers.current(), &written);
                file.layers.agent_write(layer, written);
                (state.queue_save(&writes, &path), changed_row)
            };
            let save_error = match saved.await {
                Ok(Err(error)) => Some(error),
                _ => None,
            };
            this.update(cx, |_, cx| {
                if let Some(error) = &save_error {
                    report_save_failure(resolver.as_ref(), &path, error, cx);
                }
                if let Some(project_path) = resolver.project_path(&path, cx) {
                    let at = Instant::now();
                    if let Some(row) = changed_row {
                        cx.emit(crate::AgentWriteLocation {
                            path: project_path.clone(),
                            session: session.clone(),
                            row,
                            at,
                        });
                    }
                    cx.emit(ChangeEvent::WriteObserved {
                        path: project_path.clone(),
                        session: session.clone(),
                        at,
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

    fn hunk_text(&self, id: HunkId, _cx: &App) -> Option<HunkText> {
        let state = self.state.borrow();
        state.files.values().find_map(|file| {
            file.layers.layers().iter().find_map(|layer| {
                let index = hunk_ids(&layer.review, layer.id)
                    .into_iter()
                    .position(|candidate| candidate == id)?;
                let (before, after) = layer.review.hunk_text(index)?;
                Some(HunkText { before, after })
            })
        })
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
        let id =
            self.state
                .borrow_mut()
                .commit(&self.saver, Some(epoch), &files, Vec::new(), None)?;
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
            Ok(files) => self.apply(Some(epoch), files, None, "reject", cx),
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
            Ok(files) => self.apply(Some(epoch), files, None, "resolve", cx),
            Err(error) => Task::ready(Err(error)),
        }
    }

    fn undo(&self, id: DecisionId, cx: &mut Context<AgentChangeTracker>) -> Task<Result<()>> {
        match self.undo_files(id) {
            Ok(files) => {
                let task = self.apply(None, files, Some(id), "undo", cx);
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

/// Points where tests interleave another writer with a decision's disk writes.
#[derive(Default)]
pub(crate) struct WriteHooks {
    /// After the new text is ready next to the file, right before it takes the file's place.
    pub before_swap: Option<Box<dyn Fn(&Path) + Send + Sync>>,
    /// After the text a decision displaced was read and found to match, before it is kept.
    pub after_read: Option<Box<dyn Fn(&Path) + Send + Sync>>,
    /// After each file of a decision is written.
    pub after_file: Option<Box<dyn Fn(&Path) + Send + Sync>>,
    /// Act as if the file system had no atomic exchange.
    pub no_exchange: bool,
    /// Make syncing the directory of a kept file fail.
    pub fail_kept_sync: bool,
}

/// Where a decision keeps the files it displaced. A displaced file is never unlinked: a process
/// that opened it before the swap can still write to it after the tracker read it, and those
/// writes must survive (review G15-3).
pub(crate) struct Keeper {
    directory: PathBuf,
}

/// A file a decision replaced or deleted, kept with the text the tracker read from it.
#[derive(Clone, Debug)]
pub(crate) struct Kept {
    pub path: PathBuf,
    pub read: String,
    /// Set when the kept file was moved but its directory could not be synced, so the move may
    /// not survive a power loss.
    pub unsynced: Option<String>,
}

impl Keeper {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// Move the displaced file into the keeper's directory. A rename keeps the file's identity,
    /// so writes through an open descriptor still land in it. Where the rename cannot happen
    /// (another volume), the file stays where it is, next to the original. Once the rename
    /// happened, the kept path is the new one even if syncing its directory then fails; that
    /// failure is reported on its own.
    fn keep(&self, aside: &Path, read: String, hooks: &WriteHooks) -> Kept {
        let moved = (|| {
            std::fs::create_dir_all(&self.directory)?;
            let name = aside
                .file_name()
                .context("displaced file has no name")?
                .to_string_lossy()
                .trim_start_matches('.')
                .to_owned();
            let target = self.directory.join(name);
            std::fs::rename(aside, &target)?;
            anyhow::Ok(target)
        })();
        let target = match moved {
            Ok(target) => target,
            Err(error) => {
                log::warn!(
                    "keeping the displaced {} where it is: {error:#}",
                    aside.display()
                );
                return Kept {
                    path: aside.to_path_buf(),
                    read,
                    unsynced: None,
                };
            }
        };
        let synced = if hooks.fail_kept_sync {
            Err(anyhow!(
                "syncing {} failed (injected by a test)",
                self.directory.display()
            ))
        } else {
            sync_parent(&target)
        };
        let unsynced = synced.err().map(|error| {
            log::error!(
                "kept {} but could not sync its directory: {error:#}",
                target.display()
            );
            format!("{error:#}")
        });
        Kept {
            path: target,
            read,
            unsynced,
        }
    }
}

/// What [`write_files`] did: the files it wrote and every file it displaced, rollbacks included.
#[derive(Default)]
pub(crate) struct Writes {
    pub written: Vec<Written>,
    pub kept: Vec<(PathBuf, Kept)>,
}

/// Write each file only if it still holds `expected` (`None` content deletes it). On a failure,
/// put back the files this call already wrote, but only those still holding what it wrote: a
/// person's newer edit is never rolled back. The displaced files are reported even on failure.
pub(crate) async fn write_files(
    writes: Vec<(PathBuf, String, Option<String>)>,
    hooks: &WriteHooks,
    keeper: &Keeper,
) -> (Writes, Result<()>) {
    let mut done = Writes::default();
    for (path, expected, content) in writes {
        let existed = std::fs::symlink_metadata(&path).is_ok();
        match replace_if_unchanged(&path, Some(&expected), content.as_deref(), hooks, keeper) {
            Ok(kept) => {
                if let Some(after_file) = &hooks.after_file {
                    after_file(&path);
                }
                if let Some(kept) = &kept {
                    done.kept.push((path.clone(), kept.clone()));
                }
                done.written.push(Written {
                    path,
                    original: expected,
                    content,
                    existed,
                    kept,
                });
            }
            Err(error) => {
                let reverse = reverse_writes(std::mem::take(&mut done.written));
                for (written, wrote, original) in reverse {
                    match replace_if_unchanged(
                        &written,
                        Some(&wrote),
                        original.as_deref(),
                        &WriteHooks::default(),
                        keeper,
                    ) {
                        Ok(kept) => done.kept.extend(kept.map(|kept| (written, kept))),
                        Err(error) => {
                            log::error!("putting back {}: {error:#}", written.display())
                        }
                    }
                }
                return (done, Err(error));
            }
        }
    }
    (done, Ok(()))
}

/// One file a decision wrote.
pub(crate) struct Written {
    path: PathBuf,
    original: String,
    /// `None` when the decision deleted the file.
    content: Option<String>,
    existed: bool,
    kept: Option<Kept>,
}

/// The writes that put files back as they were, newest first, each only applied while the file
/// still holds what the decision wrote. A file's text comes from its kept copy, which holds
/// anything written to it through an old descriptor after the decision read it.
fn reverse_writes(written: Vec<Written>) -> Vec<(PathBuf, String, Option<String>)> {
    written
        .into_iter()
        .rev()
        .map(|written| {
            let original = written
                .kept
                .as_ref()
                .and_then(|kept| read_text(&kept.path).log_err().flatten())
                .unwrap_or(written.original);
            (
                written.path,
                written.content.unwrap_or_default(),
                written.existed.then_some(original),
            )
        })
        .collect()
}

/// Replace `path` with `content` (or delete it when `None`) only while it holds `expected`; an
/// empty `expected` also matches a missing file. The check happens after an atomic exchange, not
/// before a rename, so a write that lands in between is swapped back instead of overwritten.
/// Where the file system has no atomic exchange, replacing fails instead. The displaced file is
/// handed to `keeper`, never unlinked.
pub(crate) fn replace_if_unchanged(
    path: &Path,
    expected: Option<&str>,
    content: Option<&str>,
    hooks: &WriteHooks,
    keeper: &Keeper,
) -> Result<Option<Kept>> {
    let expected = expected.unwrap_or_default();
    let exists = std::fs::symlink_metadata(path).is_ok();
    let changed = || {
        anyhow!(
            "{} changed on disk since the tracker last read it",
            path.display()
        )
    };
    let after_read = || {
        if let Some(after_read) = &hooks.after_read {
            after_read(path);
        }
    };
    match (exists, content) {
        (false, None) => {
            ensure!(expected.is_empty(), changed());
            Ok(None)
        }
        (false, Some(content)) => {
            ensure!(expected.is_empty(), changed());
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let temporary = write_temporary(path, content.as_bytes(), None)?;
            if let Some(before_swap) = &hooks.before_swap {
                before_swap(path);
            }
            match rename_no_replace(&temporary, path) {
                Ok(()) => sync_parent(path).map(|()| None),
                Err(error) => {
                    remove_temporary(&temporary);
                    if error.kind() == std::io::ErrorKind::AlreadyExists {
                        Err(changed())
                    } else {
                        Err(error).with_context(|| format!("creating {}", path.display()))
                    }
                }
            }
        }
        (true, None) => {
            // Move the file aside, look at what was moved, and move it back if it is not ours to
            // delete.
            let aside = temporary_path(path)?;
            if let Some(before_swap) = &hooks.before_swap {
                before_swap(path);
            }
            std::fs::rename(path, &aside)
                .with_context(|| format!("moving {} aside", path.display()))?;
            let moved = read_text(&aside).log_err().flatten();
            if moved.as_deref() == Some(expected) {
                after_read();
                let kept = keeper.keep(&aside, expected.to_owned(), hooks);
                sync_parent(path)?;
                return Ok(Some(kept));
            }
            if let Err(error) = rename_no_replace(&aside, path) {
                bail!(
                    "{} changed before it could be deleted, and was recreated since; the changed \
                     text is kept at {} ({error})",
                    path.display(),
                    aside.display()
                );
            }
            Err(changed())
        }
        (true, Some(content)) => {
            let permissions = std::fs::metadata(path)?.permissions();
            let temporary = write_temporary(path, content.as_bytes(), Some(permissions))?;
            if let Some(before_swap) = &hooks.before_swap {
                before_swap(path);
            }
            let swapped = if hooks.no_exchange {
                Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
            } else {
                exchange(&temporary, path)
            };
            match swapped {
                Ok(()) => {}
                Err(error) if exchange_unsupported(&error) => {
                    // Without an atomic exchange, a person's write between our check and the
                    // rename would be lost; refuse instead (review G15-2).
                    remove_temporary(&temporary);
                    bail!(
                        "{} is on a file system that cannot swap files atomically, so Moon will \
                         not overwrite it: a concurrent edit could be lost ({error})",
                        path.display()
                    );
                }
                Err(error) => {
                    remove_temporary(&temporary);
                    return Err(error).with_context(|| format!("replacing {}", path.display()));
                }
            }
            let replaced = read_text(&temporary).log_err().flatten();
            if replaced.as_deref() == Some(expected) {
                after_read();
                let kept = keeper.keep(&temporary, expected.to_owned(), hooks);
                sync_parent(path)?;
                return Ok(Some(kept));
            }
            // Someone wrote the file before the exchange: give their text back.
            exchange(&temporary, path)
                .with_context(|| format!("putting back {}", path.display()))?;
            let pushed_aside = read_text(&temporary).log_err().flatten();
            if pushed_aside.as_deref() == Some(content) {
                // Our text sat at the path between the two swaps, so something may have opened
                // it; keep it like any displaced file rather than unlink it.
                keeper.keep(&temporary, content.to_owned(), hooks);
            } else {
                // A second write landed on our text in the instant before it was swapped back.
                // Both of their versions survive: the newest here, the older in the file.
                log::error!(
                    "{} was written twice while a decision was applied; the newer text is kept at {}",
                    path.display(),
                    temporary.display()
                );
            }
            sync_parent(path)?;
            Err(changed())
        }
    }
}

static TEMPORARY_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn temporary_path(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("path has no parent directory")?;
    let name = path
        .file_name()
        .context("path has no file name")?
        .to_string_lossy();
    Ok(parent.join(format!(
        ".{name}.moon-decision-{}-{}",
        std::process::id(),
        TEMPORARY_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )))
}

fn write_temporary(
    path: &Path,
    content: &[u8],
    permissions: Option<std::fs::Permissions>,
) -> Result<PathBuf> {
    use std::io::Write as _;
    loop {
        let temporary = temporary_path(path)?;
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("creating a temporary file for {}", path.display()));
            }
        };
        let written = file
            .write_all(content)
            .and_then(|()| match &permissions {
                Some(permissions) => file.set_permissions(permissions.clone()),
                None => Ok(()),
            })
            .and_then(|()| file.sync_all());
        if let Err(error) = written {
            remove_temporary(&temporary);
            return Err(error.into());
        }
        return Ok(temporary);
    }
}

fn remove_temporary(temporary: &Path) {
    if let Err(error) = std::fs::remove_file(temporary) {
        log::warn!("could not remove {}: {error}", temporary.display());
    }
}

fn sync_parent(path: &Path) -> Result<()> {
    let parent = path.parent().context("path has no parent directory")?;
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn exchange_unsupported(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::Unsupported
        || matches!(error.raw_os_error(), Some(code) if code == libc::EINVAL || code == libc::ENOTSUP)
}

#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
fn path_c_string(path: &Path) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt as _;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))
}

/// Atomically swap two paths.
fn exchange(first: &Path, second: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let (first, second) = (path_c_string(first)?, path_c_string(second)?);
        // SAFETY: both pointers are valid NUL-terminated paths for the duration of the call.
        let result =
            unsafe { libc::renamex_np(first.as_ptr(), second.as_ptr(), libc::RENAME_SWAP) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let (first, second) = (path_c_string(first)?, path_c_string(second)?);
        // SAFETY: both pointers are valid NUL-terminated paths for the duration of the call.
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                first.as_ptr(),
                libc::AT_FDCWD,
                second.as_ptr(),
                libc::RENAME_EXCHANGE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    {
        let _ = (first, second);
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }
}

/// Rename `from` to `to`, failing with `AlreadyExists` instead of replacing an existing `to`.
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let (from_c, to_c) = (path_c_string(from)?, path_c_string(to)?);
        // SAFETY: both pointers are valid NUL-terminated paths for the duration of the call.
        if unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_EXCL) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if !exchange_unsupported(&error) {
            return Err(error);
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let (from_c, to_c) = (path_c_string(from)?, path_c_string(to)?);
        // SAFETY: both pointers are valid NUL-terminated paths for the duration of the call.
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from_c.as_ptr(),
                libc::AT_FDCWD,
                to_c.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if !exchange_unsupported(&error) {
            return Err(error);
        }
    }
    // A hard link fails when `to` exists, which makes the create exclusive without renameat2.
    std::fs::hard_link(from, to)?;
    std::fs::remove_file(from)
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

fn report_save_failure(
    resolver: &dyn PathResolver,
    path: &Path,
    error: &anyhow::Error,
    cx: &mut Context<AgentChangeTracker>,
) {
    if let Some(project_path) = resolver.project_path(path, cx) {
        cx.emit(ChangeEvent::SaveFailed {
            path: project_path,
            error: format!("{error:#}").into(),
        });
    }
}

/// Record each kept file in the ledger; returns the kept paths that could not be recorded, with
/// the error, so the person hears about them.
fn record_kept_files(
    ledger: &Ledger,
    session: &str,
    kept: &[(PathBuf, Kept)],
) -> Vec<(PathBuf, String)> {
    let now = unix_now();
    let mut failed = Vec::new();
    for (path, kept) in kept {
        if let Err(error) = ledger
            .record_kept_file(session, path, &kept.path, &kept.read, now)
            .with_context(|| format!("recording the kept copy {}", kept.path.display()))
        {
            log::error!("{error:#}");
            failed.push((kept.path.clone(), format!("{error:#}")));
        }
    }
    failed
}

fn report_kept_files(
    resolver: &dyn PathResolver,
    kept: &[(PathBuf, Kept)],
    unrecorded: &[(PathBuf, String)],
    cx: &mut Context<AgentChangeTracker>,
) {
    for (path, kept) in kept {
        let not_recorded = unrecorded
            .iter()
            .find(|(kept_path, _)| *kept_path == kept.path)
            .map(|(_, error)| KeptFileIssue::NotRecorded(error.clone().into()));
        let not_synced = kept
            .unsynced
            .as_ref()
            .map(|error| KeptFileIssue::NotSynced(error.clone().into()));
        for issue in not_recorded.into_iter().chain(not_synced) {
            cx.emit(ChangeEvent::KeptFileNeedsAttention {
                path: resolver.project_path(path, cx),
                kept_path: kept.path.clone(),
                issue,
            });
        }
    }
}

fn last_changed_row(before: &str, after: &str) -> Option<u32> {
    if before == after {
        return None;
    }
    let mut old = before.split_inclusive('\n');
    let mut new = after.split_inclusive('\n');
    let mut first = 0;
    while let (Some(left), Some(right)) = (old.clone().next(), new.clone().next()) {
        if left != right {
            break;
        }
        old.next();
        new.next();
        first += 1;
    }
    let mut count = new.clone().count();
    while let (Some(left), Some(right)) = (old.next_back(), new.next_back()) {
        if left != right {
            break;
        }
        count -= 1;
    }
    // A deletion has no new line, so point at its insertion boundary.
    let row =
        (first + count.saturating_sub(1)).min(after.bytes().filter(|byte| *byte == b'\n').count());
    u32::try_from(row).ok()
}

#[cfg(test)]
mod write_location_tests {
    use super::last_changed_row;
    #[test]
    fn detects_last_changed_line() {
        assert_eq!(last_changed_row("a\nb\nc", "a\nnew\nc"), Some(1));
        assert_eq!(last_changed_row("a\nb\nc", "a\nc"), Some(1));
        assert_eq!(last_changed_row("a\nc", "a\nx\ny\nc"), Some(2));
        assert_eq!(last_changed_row("é", "é"), None);
    }
}
