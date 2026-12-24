use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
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
use gpui::{App, AppContext as _, Context, Task, TaskExt as _};
use project::ProjectPath;
use text::{Bias, BufferId, Point};
use util::ResultExt as _;

use crate::{
    AgentChangeTracker, AgentHunk, BaselineSource, ChangeEvent, ChangeTrackerBackend,
    ConflictSource, DecidedChange, DecisionId, FileWithout, HunkFilter, HunkId, HunkStatus,
    HunkText, KeptFileIssue, NewNote, NoteId, OverlayNote, PieceStats, Resolution, ReviewEpoch,
    RewindFailed, RewindFile, RewindOutcome, RewindPlan, SessionKey, StoredTurnRecord, TurnEnd,
    TurnId, TurnStart, TurnSummary, Verdict,
    baseline::TurnBaselines,
    checkpoints::{
        COMMAND_FILE_LIMIT, FileState, MISSING, NotCapturedReason, Outsider, SettledFile,
        content_hash, plan_rewind, read_state,
    },
    history::DecisionKey,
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
    /// What the gate read, once a person's save has taken its place in `baseline`.
    read_at_gate: Option<String>,
    source: BaselineSource,
    created: bool,
}

/// A file a decision writes.
#[derive(Clone)]
struct PlannedFile {
    path: PathBuf,
    decision: FileDecision,
    /// Whether the file exists before and after, for a rewind. A review decision leaves this out:
    /// it deletes a file exactly when the agent created it and nothing of it is left.
    existence: Option<(bool, bool)>,
    /// Permissions for a file the decision brings back.
    mode: Option<u32>,
}

/// Garbage collection leaves a session alone for this long after a decision on it, so the
/// decision can be undone.
const UNDO_KEPT_SECONDS: i64 = 24 * 60 * 60;

struct Decision {
    epoch: ReviewEpoch,
    files: Vec<PlannedFile>,
    /// The files this decision displaced, kept instead of unlinked.
    kept: Vec<(PathBuf, Kept)>,
    undone: bool,
    /// Unix time in seconds.
    at: i64,
}

struct PersonSave {
    hash: String,
    /// The value of `observations` when it was noted.
    at: u64,
}

#[derive(Default)]
struct State {
    files: BTreeMap<PathBuf, TrackedFile>,
    /// Baselines captured at a pre-write gate whose write has not been seen yet.
    captures: HashMap<(SessionKey, PathBuf), Capture>,
    /// The turns in progress, each with the value of `observations` when it began.
    turns: HashMap<TurnId, (SessionKey, u64)>,
    turn_baselines: HashMap<SessionKey, (TurnId, Arc<TurnBaselines>)>,
    /// The files each turn changed.
    turn_files: HashMap<TurnId, (SessionKey, HashSet<PathBuf>)>,
    /// When the tracker last learned a file's content, and whether the file existed then.
    observed: HashMap<PathBuf, (u64, bool)>,
    observations: u64,
    /// The text a person last gave each file.
    person_text: HashMap<PathBuf, PersonSave>,
    /// Saves by a person that the queue has not reached yet, oldest first.
    unfollowed: HashMap<PathBuf, VecDeque<String>>,
    /// What a gate's checkpoint held, where a person's save has taken its place.
    checked_at_gate: HashMap<(TurnId, PathBuf), FileState>,
    partial: HashSet<SessionKey>,
    epochs: HashMap<ReviewEpoch, SessionKey>,
    inline_epochs: HashMap<SessionKey, ReviewEpoch>,
    decisions: HashMap<DecisionId, Decision>,
    decision_order: Vec<DecisionId>,
    next_epoch: u64,
    next_decision: u64,
    next_save: u64,
}

impl State {
    fn live_turn(&self, session: &SessionKey) -> Option<TurnId> {
        self.turns
            .iter()
            .filter(|(_, (owner, _))| owner == session)
            .map(|(turn, _)| *turn)
            .max_by_key(|turn| turn.0)
    }

    /// Whether memory still holds something of the session that garbage collection may not drop:
    /// a turn, a change to review, or a decision the person may want to undo.
    fn needs_session(&self, session: &str, now: i64) -> bool {
        let is_session = |key: &SessionKey| session_id(key) == session;
        self.turns.values().any(|(owner, _)| is_session(owner))
            || self.turn_baselines.keys().any(is_session)
            || self.captures.keys().any(|(owner, _)| is_session(owner))
            || self.files.values().any(|file| {
                file.info.iter().any(|(layer, info)| {
                    is_session(&info.session) && !file.layers.hunks(*layer).is_empty()
                })
            })
            || self.decisions.values().any(|decision| {
                !decision.undone
                    && decision.at + UNDO_KEPT_SECONDS > now
                    && self.epochs.get(&decision.epoch).is_some_and(is_session)
            })
    }

    fn observe(&mut self, path: &Path, exists: bool) {
        self.observations += 1;
        self.observed
            .insert(path.to_path_buf(), (self.observations, exists));
    }

    /// What the tracker knows the file to hold, if it learned that after `observations`.
    fn seen_since(&self, path: &Path, observations: u64) -> Option<FileState> {
        let (at, exists) = self.observed.get(path)?;
        let file = self.files.get(path)?;
        (*at > observations)
            .then(|| FileState::from_text(exists.then(|| file.layers.current().to_owned())))
    }

    /// What a checkpoint of `path` needs from memory. `None` when the turn is over.
    fn touch(&mut self, session: &SessionKey, turn: TurnId, path: &Path) -> Option<Touch> {
        let observations = self
            .turns
            .get(&turn)
            .map(|(_, observations)| *observations)?;
        self.turn_files
            .entry(turn)
            .or_insert_with(|| (session.clone(), HashSet::default()))
            .1
            .insert(path.to_path_buf());
        Some(Touch {
            turn,
            session_id: session_id(session),
            path: path.to_path_buf(),
            seen: self.seen_since(path, observations),
            baselines: self
                .turn_baselines
                .get(session)
                .map(|(_, baselines)| baselines.clone()),
            person_text: self.person_text.get(path).map(|save| save.hash.clone()),
            checked_at_gate: None,
            saved_since_reported: false,
        })
    }

    /// When a person saved over a write before it was recorded: what the file held before that
    /// write, and what they saved. Nobody can tell whose each line of the difference is.
    fn person_over(
        &self,
        path: &Path,
        capture: &Capture,
        written: &str,
    ) -> Option<(String, String)> {
        let before = capture.baseline.clone()?;
        if let Some(saved) = self.unfollowed.get(path).and_then(VecDeque::back) {
            return Some((before, saved.clone()));
        }
        let read = capture.read_at_gate.clone()?;
        let person = self.person_text.get(path)?;
        (person.hash == content_hash(written.as_bytes())).then(|| (read, written.to_owned()))
    }

    fn person_saves_since(&self, observations: u64) -> Vec<PathBuf> {
        self.person_text
            .iter()
            .filter(|(_, save)| save.at > observations)
            .map(|(path, _)| path.clone())
            .collect()
    }

    fn prepare_saves<'a>(
        &mut self,
        files: impl IntoIterator<Item = (&'a PathBuf, FileLayers)>,
    ) -> Vec<PreparedSave> {
        files
            .into_iter()
            .map(|(path, layers)| {
                let generation = self.next_save;
                self.next_save += 1;
                PreparedSave {
                    generation,
                    path: path.clone(),
                    layers,
                }
            })
            .collect()
    }

    fn tracked_layers<'a>(&self, files: &'a [PlannedFile]) -> Vec<(&'a PathBuf, FileLayers)> {
        files
            .iter()
            .filter_map(|file| Some((&file.path, self.files.get(&file.path)?.layers.clone())))
            .collect()
    }

    fn ensure_unchanged(&self, files: &[PlannedFile]) -> Result<()> {
        for PlannedFile { path, decision, .. } in files {
            let unchanged = match self.files.get(path) {
                Some(file) => file.layers == decision.before,
                // A rewind also writes files no session reviews.
                None => decision.before.layers().is_empty(),
            };
            ensure!(
                unchanged,
                "{} changed while the decision was being written",
                path.display()
            );
        }
        Ok(())
    }

    fn take_after(&mut self, files: &[PlannedFile]) {
        for PlannedFile { path, decision, .. } in files {
            if let Some(file) = self.files.get_mut(path) {
                file.layers = decision.after.clone();
            }
        }
    }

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
                self.save_now(saver, &[path])
                    .with_context(|| unsaved(path, &failure))?;
            }
        }
        Ok(())
    }

    /// Move the files to the decision's result, save them, and record the decision, all or
    /// nothing: when the save fails, nothing changes and the error returns. Blocks on the
    /// ledger's sync, which [`Handles::apply`] leaves to a background task.
    fn commit(
        &mut self,
        saver: &Saver,
        epoch: ReviewEpoch,
        files: &[PlannedFile],
    ) -> Result<DecisionId> {
        self.ensure_unchanged(files)?;
        let paths: Vec<&PathBuf> = files.iter().map(|file| &file.path).collect();
        self.ensure_saved(saver, &paths)?;
        self.take_after(files);
        // One transaction: when it fails, the ledger still holds every file as it was before.
        if let Err(error) = self.save_now(saver, &paths) {
            for PlannedFile { path, decision, .. } in files {
                if let Some(file) = self.files.get_mut(path) {
                    file.layers = decision.before.clone();
                }
            }
            return Err(error);
        }
        self.record_decision(Some(epoch), files, Vec::new(), None)
    }

    /// Record a decision whose files are saved, or mark the undone one.
    fn record_decision(
        &mut self,
        epoch: Option<ReviewEpoch>,
        files: &[PlannedFile],
        kept: Vec<(PathBuf, Kept)>,
        undo_of: Option<DecisionId>,
    ) -> Result<DecisionId> {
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
                        at: unix_now(),
                    },
                );
                self.decision_order.push(id);
                id
            }
            (None, None) => bail!("a decision needs an epoch"),
        })
    }

    /// Whether a decision that leaves `after` undoes everything about a file an agent created.
    fn leaves_no_file(&self, path: &Path, after: &FileLayers) -> bool {
        after.current().is_empty()
            && self.files.get(path).is_some_and(|file| {
                after.layers().iter().all(|layer| {
                    file.info.get(&layer.id).is_some_and(|info| info.created)
                        && layer.review.baseline().is_empty()
                })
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

struct PreparedSave {
    generation: u64,
    path: PathBuf,
    layers: FileLayers,
}

impl Saver {
    fn save_prepared(&self, saves: &[PreparedSave]) -> Result<()> {
        let saves: Vec<_> = saves
            .iter()
            .map(|save| (save.generation, save.path.as_path(), &save.layers))
            .collect();
        self.save(&saves)
    }

    /// [`State::ensure_saved`], away from the main thread.
    fn ensure_saved(&self, saves: &[PreparedSave]) -> Result<()> {
        for save in saves {
            if let Some(failure) = self.failure(&save.path) {
                self.save(&[(save.generation, &save.path, &save.layers)])
                    .with_context(|| unsaved(&save.path, &failure))?;
            }
        }
        Ok(())
    }
}

fn unsaved(path: &Path, failure: &str) -> String {
    format!(
        "the review of {} could not be saved to the ledger ({failure}); decisions on it wait \
         until it can be saved",
        path.display()
    )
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
    turn_files: HashMap<u64, (String, HashSet<PathBuf>)>,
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
    /// Sets this opening of the ledger apart in the decision history.
    run: String,
    /// The latest recorded agent write, turn end or rewind. Each one waits for the one before,
    /// so two writes to a file are never applied out of order.
    last_agent_write: LastStep,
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
        // The review does not depend on this, so it does not fail with it.
        let turn_files = ledger.files_by_turn().log_err().unwrap_or_default();
        Ok(Restored {
            snapshot,
            turn_files,
            disk,
        })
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
        for (turn, (session, files)) in restored.turn_files {
            if let Some(session) = sessions.get(&session) {
                state
                    .turn_files
                    .insert(TurnId(turn), (session.clone(), files));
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
            run: format!(
                "{:x}-{:x}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_nanos()),
                std::process::id()
            ),
            last_agent_write: Rc::default(),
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

    /// Clean the ledger up (Q11) and tell the person about kept files that hold text written
    /// after a decision, which are never removed automatically.
    pub fn collect_garbage(
        &self,
        now: i64,
        keep_for_seconds: i64,
        max_blob_bytes: u64,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<crate::ledger::Collected>> {
        let handles = self.handles();
        let last_step = self.last_agent_write.clone();
        let resolver = self.resolver.clone();
        let trash = self.trash.clone();
        let ledger = self.ledger.clone();
        let (requests, mut incoming) =
            mpsc::unbounded::<(String, bool, oneshot::Sender<Result<bool>>)>();
        cx.spawn(async move |this, cx| {
            let collected = cx.background_spawn(async move {
                let drop_session = move |session: String, force: bool| {
                    let requests = requests.clone();
                    async move {
                        let (reply, dropped) = oneshot::channel();
                        requests.unbounded_send((session, force, reply))?;
                        dropped.await.context("the change tracker closed")?
                    }
                    .boxed()
                };
                ledger
                    .collect_garbage_with(
                        now,
                        keep_for_seconds,
                        max_blob_bytes,
                        &*trash,
                        &drop_session,
                    )
                    .await
            });
            while let Some((session, force, reply)) = incoming.next().await {
                let step = this.update(cx, |_, cx| {
                    let handles = handles.clone();
                    // In line with agent writes, which could be about to use the session.
                    queue(
                        &last_step,
                        async move |_, cx| handles.drop_session(&session, force, now, cx).await,
                        cx,
                    )
                })?;
                if reply.send(step.await).is_err() {
                    log::debug!("garbage collection stopped early");
                }
            }
            let collected = collected.await?;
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

    /// A person changed a file; `content` is what the file on disk now holds.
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
            state.observe(&path, std::fs::symlink_metadata(&path).is_ok());
            if origin == Origin::Human {
                let at = state.observations;
                let hash = content_hash(content.as_bytes());
                state
                    .person_text
                    .insert(path.clone(), PersonSave { hash, at });
                state
                    .unfollowed
                    .entry(path.clone())
                    .or_default()
                    .push_back(content.clone());
                let sessions: Vec<(SessionKey, TurnId)> = state
                    .turn_baselines
                    .iter()
                    .map(|(session, (turn, _))| (session.clone(), *turn))
                    .collect();
                for (session, turn) in sessions {
                    let unreviewed = state
                        .files
                        .get(&path)
                        .is_none_or(|file| !file.info.values().any(|info| info.session == session));
                    let untouched = state
                        .turn_files
                        .get(&turn)
                        .is_none_or(|(_, files)| !files.contains(&path));
                    if (unreviewed || untouched)
                        && let Some((_, baselines)) = state.turn_baselines.get_mut(&session)
                    {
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
        if origin == Origin::Human {
            // In line with the gates and the reported writes, so it is clear which of them came
            // before the person's save.
            let handles = self.handles();
            let path = path.clone();
            self.queue(
                async move |_, cx| {
                    handles.follow_person_save(path, cx).await;
                    Ok(())
                },
                cx,
            )
            .detach_and_log_err(cx);
        }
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
    ) -> Result<Vec<PlannedFile>> {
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
            .map(|(path, (before, after))| PlannedFile {
                path,
                decision: FileDecision { before, after },
                existence: None,
                mode: None,
            })
            .collect())
    }

    /// The changes at `places` as the history keeps them.
    fn decided(
        &self,
        ids: &[HunkId],
        places: &[(PathBuf, LayerId, usize)],
        verdict: Verdict,
    ) -> Vec<(HunkId, DecidedChange)> {
        let state = self.state.borrow();
        let decided_at = unix_now();
        ids.iter()
            .zip(places)
            .filter_map(|(id, (path, layer, index))| {
                let file = state.files.get(path)?;
                let session = &file.info.get(layer)?.session;
                let review = &file
                    .layers
                    .layers()
                    .iter()
                    .find(|entry| entry.id == *layer)?
                    .review;
                let (before, after) = review.hunk_text(*index)?;
                let row = review.hunks().get(*index)?.current_lines.start as u32;
                let turn = state
                    .turn_files
                    .iter()
                    .filter(|(_, (owner, files))| owner == session && files.contains(path))
                    .map(|(turn, _)| turn.0)
                    .max();
                Some((
                    *id,
                    DecidedChange {
                        abs_path: path.clone(),
                        row,
                        before,
                        after,
                        verdict,
                        reason: None,
                        provider: session.provider.to_string().into(),
                        session: session.session_id.clone(),
                        turn,
                        decided_at,
                    },
                ))
            })
            .collect()
    }

    /// The history is a by-product: when it cannot be written, the decision still stands.
    fn remember_decided(
        &self,
        id: DecisionId,
        changes: Vec<(HunkId, DecidedChange)>,
        cx: &App,
    ) -> Task<()> {
        let key = DecisionKey::new(&self.run, id);
        let recorded = self.query(cx, move |ledger| ledger.record_decided(&key, &changes));
        cx.background_spawn(async move {
            recorded.await.log_err();
        })
    }

    fn remember_rejected(
        &self,
        decided: Task<Result<DecisionId>>,
        changes: Vec<(HunkId, DecidedChange)>,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>> {
        let ledger = self.ledger.clone();
        let run = self.run.clone();
        cx.background_spawn(async move {
            let id = decided.await?;
            ledger
                .record_decided(&DecisionKey::new(&run, id), &changes)
                .log_err();
            Ok(id)
        })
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

    fn handles(&self) -> Handles {
        Handles {
            ledger: self.ledger.clone(),
            saver: self.saver.clone(),
            resolver: self.resolver.clone(),
            state: self.state.clone(),
            writes: self.writes.clone(),
            hooks: self.write_hooks.borrow().clone(),
        }
    }

    /// Run `work` after everything already queued behind [`DiskBackend::last_agent_write`], and
    /// queue it there itself. It runs to its end even if the returned task is dropped.
    fn queue<T: Send + 'static>(
        &self,
        work: impl AsyncFnOnce(gpui::WeakEntity<AgentChangeTracker>, &mut gpui::AsyncApp) -> Result<T>
        + 'static,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<T>> {
        queue(&self.last_agent_write, work, cx)
    }

    fn query<T: Send + 'static>(
        &self,
        cx: &App,
        query: impl FnOnce(&Ledger) -> Result<T> + Send + 'static,
    ) -> Task<Result<T>> {
        let ledger = self.ledger.clone();
        cx.background_spawn(async move { query(&ledger) })
    }

    /// Tell the review that a turn's row changed, once it did.
    fn announce_turn(
        &self,
        turn: TurnId,
        saved: Task<Result<()>>,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<()>> {
        let session = {
            let state = self.state.borrow();
            state
                .turns
                .get(&turn)
                .map(|(session, _)| session)
                .or_else(|| state.turn_files.get(&turn).map(|(session, _)| session))
                .cloned()
        };
        cx.spawn(async move |this, cx| {
            saved.await?;
            if let Some(session) = session {
                this.update(cx, |_, cx| cx.emit(ChangeEvent::TurnsChanged { session }))?;
            }
            Ok(())
        })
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

type LastStep = Rc<RefCell<Option<Shared<Task<()>>>>>;

fn queue<T: Send + 'static>(
    last: &LastStep,
    work: impl AsyncFnOnce(gpui::WeakEntity<AgentChangeTracker>, &mut gpui::AsyncApp) -> Result<T>
    + 'static,
    cx: &mut Context<AgentChangeTracker>,
) -> Task<Result<T>> {
    let previous = last.borrow().clone();
    let (done, result) = oneshot::channel();
    let task = cx.spawn(async move |this, cx| {
        if let Some(previous) = previous {
            previous.await;
        }
        if done.send(work(this, cx).await).is_err() {
            log::debug!("nobody waits for this change tracker step");
        }
    });
    last.replace(Some(task.shared()));
    cx.background_spawn(async move { result.await.context("the change tracker closed")? })
}

/// What a step that outlives the call that started it needs from the backend.
#[derive(Clone)]
struct Handles {
    ledger: Arc<Ledger>,
    saver: Arc<Saver>,
    resolver: Rc<dyn PathResolver>,
    state: Rc<RefCell<State>>,
    writes: mpsc::UnboundedSender<LedgerWrite>,
    hooks: Arc<WriteHooks>,
}

impl Handles {
    /// The files an undo writes, before looking at the kept copies: it only runs while every file
    /// is as the decision left it.
    fn ensure_undoable(&self, id: DecisionId) -> Result<()> {
        let state = self.state.borrow();
        let decision = state
            .decisions
            .get(&id)
            .ok_or_else(|| anyhow!("unknown decision"))?;
        ensure!(!decision.undone, "decision already undone");
        for PlannedFile {
            path,
            decision: file_decision,
            ..
        } in &decision.files
        {
            let Some(current) = state.files.get(path).map(|file| &file.layers) else {
                ensure!(
                    file_decision.after.layers().is_empty(),
                    "{} is no longer tracked",
                    path.display()
                );
                continue;
            };
            ensure!(
                *current == file_decision.after,
                "{} changed after the decision; undo would discard those changes",
                path.display()
            );
        }
        Ok(())
    }

    fn undo(
        self,
        id: DecisionId,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>> {
        if let Err(error) = self.ensure_undoable(id) {
            return Task::ready(Err(error));
        }
        let kept = self
            .state
            .borrow()
            .decisions
            .get(&id)
            .map(|decision| decision.kept.clone())
            .unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let kept = cx
                .background_spawn(async move { kept.into_iter().map(ReadBack::new).collect() })
                .await;
            this.update(cx, |_, cx| {
                let files = self.undo_files(id, kept)?;
                anyhow::Ok(self.apply(None, files, Some(id), "undo", cx))
            })??
            .await
        })
    }

    fn undo_files(
        &self,
        id: DecisionId,
        mut kept: HashMap<PathBuf, ReadBack>,
    ) -> Result<Vec<PlannedFile>> {
        self.ensure_undoable(id)?;
        let state = self.state.borrow();
        let decision = state
            .decisions
            .get(&id)
            .ok_or_else(|| anyhow!("unknown decision"))?;
        // Swap before and after so `apply` writes the "before" text over the "after" text. Where
        // the kept copy of a displaced file grew after the decision read it, something wrote to
        // it through an old descriptor: bring that text back as the person's edit.
        Ok(decision
            .files
            .iter()
            .map(|file| {
                let PlannedFile {
                    path,
                    decision: file_decision,
                    existence,
                    ..
                } = file;
                let mut after = file_decision.before.clone();
                let kept = kept.remove(path).unwrap_or_default();
                if let Some(text) = kept.grown {
                    after.human_edit(text);
                }
                PlannedFile {
                    path: path.clone(),
                    decision: FileDecision {
                        before: file_decision.after.clone(),
                        after,
                    },
                    existence: existence.map(|(before, after)| (after, before)),
                    mode: kept.mode,
                }
            })
            .collect())
    }

    /// Write every file whose text a decision changes, then commit the decision. Files are only
    /// overwritten while they still hold what the tracker last saw.
    fn apply(
        self,
        epoch: Option<ReviewEpoch>,
        files: Vec<PlannedFile>,
        undo_of: Option<DecisionId>,
        kind: &'static str,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<DecisionId>> {
        let Handles {
            ledger,
            saver,
            resolver,
            state: shared_state,
            hooks,
            writes: writer,
        } = self;
        let writes: Vec<(PathBuf, String, Option<String>)> = {
            let state = shared_state.borrow();
            files
                .iter()
                .filter(|file| {
                    file.decision.before.current() != file.decision.after.current()
                        || file
                            .existence
                            .is_some_and(|(before, after)| before != after)
                })
                .map(|file| {
                    let PlannedFile {
                        path,
                        decision,
                        existence,
                        ..
                    } = file;
                    let delete = match existence {
                        Some((_, exists_after)) => !exists_after,
                        None => state.leaves_no_file(path, &decision.after),
                    };
                    (
                        path.clone(),
                        decision.before.current().to_owned(),
                        (!delete).then(|| decision.after.current().to_owned()),
                    )
                })
                .collect()
        };
        let saved_before = {
            let mut state = shared_state.borrow_mut();
            let layers = state.tracked_layers(&files);
            state.prepare_saves(layers)
        };
        let (session, epoch_number) = {
            let state = shared_state.borrow();
            let epoch = epoch.or_else(|| {
                undo_of.and_then(|id| state.decisions.get(&id).map(|decision| decision.epoch))
            });
            let session = epoch
                .and_then(|epoch| state.epochs.get(&epoch))
                .map(session_id)
                .unwrap_or_default();
            (session, epoch.map(|epoch| epoch.0).unwrap_or(0))
        };
        let keeper = Arc::new(Keeper::new(ledger.kept_directory(&session)));
        let state = shared_state;
        cx.spawn(async move |this, cx| {
            let files_for_record: Vec<_> = files
                .iter()
                .map(|file| (file.path.clone(), file.decision.clone()))
                .collect();
            let existence: Option<Vec<_>> = files.iter().map(|file| file.existence).collect();
            let modes: Vec<_> = files
                .iter()
                .filter_map(|file| Some((file.path.clone(), file.mode?)))
                .collect();
            let (decision_row, written, unrecorded, result) = cx
                .background_spawn({
                    let keeper = keeper.clone();
                    let ledger = ledger.clone();
                    let saver = saver.clone();
                    let session = session.clone();
                    async move {
                        saver.ensure_saved(&saved_before)?;
                        // Durable before the swap, so a kill while the new text is being put in
                        // place can still be finished or dropped from these two snapshots.
                        let decision_row = ledger.begin_applying(
                            epoch_number,
                            kind,
                            &files_for_record,
                            existence.as_deref(),
                        )?;
                        let (written, result) = write_files(writes, &hooks, &keeper).await;
                        if result.is_ok() {
                            restore_modes(&modes, &written.written);
                            if matches!(kind, "undo" | "reject" | "rewind") {
                                crash_point(kind);
                            }
                        } else {
                            ledger.cancel_decision(decision_row).log_err();
                        }
                        let unrecorded = record_kept_files(&ledger, &session, &written.kept);
                        anyhow::Ok((decision_row, written, unrecorded, result))
                    }
                })
                .await?;
            this.update(cx, |_, cx| {
                report_kept_files(resolver.as_ref(), &written.kept, &unrecorded, cx)
            })?;
            if let Err(error) = result {
                if kind == "rewind" {
                    return Err(RewindFailed {
                        files: written.failed,
                    }
                    .into());
                }
                return Err(error);
            }
            let prepared = {
                let mut state = state.borrow_mut();
                state.ensure_unchanged(&files).map(|()| {
                    let after = files
                        .iter()
                        .filter(|file| state.files.contains_key(&file.path))
                        .map(|file| (&file.path, file.decision.after.clone()))
                        .collect::<Vec<_>>();
                    state.prepare_saves(after)
                })
            };
            // One transaction: when it fails, the ledger still holds every file as it was before.
            let saved = match prepared {
                Ok(after) => {
                    let saver = saver.clone();
                    cx.background_spawn(async move { saver.save_prepared(&after) })
                        .await
                }
                Err(error) => Err(error),
            };
            let committed = saved.and_then(|()| {
                let mut state = state.borrow_mut();
                if let Err(error) = state.ensure_unchanged(&files) {
                    // The ledger is ahead of the review now. Bring it back to what the review
                    // holds; a failure blocks decisions on the file until a save works.
                    for file in &files {
                        drop(state.queue_save(&writer, &file.path));
                    }
                    return Err(error);
                }
                state.take_after(&files);
                for file in &written.written {
                    state.observe(&file.path, file.content.is_some());
                }
                state.record_decision(epoch, &files, written.kept.clone(), undo_of)
            });
            let id = match committed {
                Ok(id) => {
                    cx.background_spawn({
                        let ledger = ledger.clone();
                        async move {
                            if let Err(error) = ledger.finish_decision(decision_row) {
                                log::error!(
                                    "marking decision {decision_row} applied failed: {error:#}"
                                );
                            }
                            let hash = |text: &str| content_hash(text.as_bytes());
                            let left: Vec<_> = written
                                .written
                                .iter()
                                .map(|file| {
                                    (
                                        file.path.clone(),
                                        if file.existed {
                                            hash(&file.original)
                                        } else {
                                            MISSING.to_owned()
                                        },
                                        file.content
                                            .as_deref()
                                            .map_or_else(|| MISSING.to_owned(), hash),
                                    )
                                })
                                .collect();
                            // When this fails, a later rewind keeps these files instead of
                            // restoring them.
                            ledger.follow_decision(&left).log_err();
                        }
                    })
                    .await;
                    id
                }
                Err(error) => {
                    // The decision is not recorded, so its text must not stay on disk either.
                    // Leave the applying row if the reverse fails: reopening compares the file
                    // with the snapshots and finishes or drops it.
                    let (reversed, unrecorded) = cx
                        .background_spawn(async move {
                            let reverse = reverse_writes(written.written);
                            let (reversed, result) =
                                write_files(reverse, &WriteHooks::default(), &keeper).await;
                            if result.is_ok() {
                                ledger.cancel_decision(decision_row).log_err();
                            }
                            result
                                .context(
                                    "undoing the disk writes of a decision that could not be saved",
                                )
                                .log_err();
                            let unrecorded = record_kept_files(&ledger, &session, &reversed.kept);
                            (reversed, unrecorded)
                        })
                        .await;
                    this.update(cx, |_, cx| {
                        report_kept_files(resolver.as_ref(), &reversed.kept, &unrecorded, cx)
                    })?;
                    return Err(error);
                }
            };
            this.update(cx, |_, cx| {
                let paths = files
                    .iter()
                    .filter_map(|file| resolver.project_path(&file.path, cx))
                    .collect();
                cx.emit(ChangeEvent::DecisionApplied { id });
                cx.emit(ChangeEvent::HunksChanged { paths });
                cx.notify();
            })?;
            Ok(id)
        })
    }

    /// Forget a session in memory, then in the ledger. Memory goes first: it would otherwise save
    /// layers that the ledger no longer has. Refuses while anything still needs the session.
    async fn drop_session(
        &self,
        session: &str,
        force: bool,
        now: i64,
        cx: &mut gpui::AsyncApp,
    ) -> Result<bool> {
        let saves = {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            if state.needs_session(session, now) {
                return Ok(false);
            }
            let mut changed = Vec::new();
            for (path, file) in &mut state.files {
                let layers: Vec<LayerId> = file
                    .info
                    .iter()
                    .filter(|(_, info)| session_id(&info.session) == session)
                    .map(|(layer, _)| *layer)
                    .collect();
                if !layers.is_empty() {
                    file.layers.remove_reviewed(&layers);
                    file.info.retain(|layer, _| !layers.contains(layer));
                    changed.push(path.clone());
                }
            }
            state
                .turn_files
                .retain(|_, (owner, _)| session_id(owner) != session);
            changed
                .iter()
                .map(|path| state.queue_save(&self.writes, path))
                .collect::<Vec<_>>()
        };
        for saved in saves {
            saved.await.context("the change tracker closed")??;
        }
        let ledger = self.ledger.clone();
        let session = session.to_owned();
        cx.background_spawn(async move { ledger.drop_reviewed_session(&session, force) })
            .await
    }

    async fn capture_review_baseline(
        &self,
        session: SessionKey,
        path: PathBuf,
        cx: &mut gpui::AsyncApp,
    ) -> Result<BaselineSource> {
        {
            let state = self.state.borrow();
            if let Some(capture) = state.captures.get(&(session.clone(), path.clone())) {
                return Ok(capture.source);
            }
            if let Some(info) = state
                .files
                .get(&path)
                .and_then(|file| file.info.values().find(|info| info.session == session))
            {
                return Ok(info.source);
            }
        }
        let (layer, baseline) = cx
            .background_spawn({
                let ledger = self.ledger.clone();
                let hooks = self.hooks.clone();
                let session_name = session_id(&session);
                let path = path.clone();
                async move {
                    let baseline = read_text(&path)?;
                    let layer = ledger.add_layer(
                        &session_name,
                        &path,
                        Some(baseline.as_deref().unwrap_or_default().as_bytes()),
                        BaselineSource::PreWrite,
                        baseline.is_none(),
                    )?;
                    hooks.captured();
                    anyhow::Ok((layer, baseline))
                }
            })
            .await?;
        self.state.borrow_mut().captures.insert(
            (session, path),
            Capture {
                layer,
                created: baseline.is_none(),
                baseline: Some(baseline.unwrap_or_default()),
                read_at_gate: None,
                source: BaselineSource::PreWrite,
            },
        );
        Ok(BaselineSource::PreWrite)
    }

    /// A person saved a file that a gate may already have read, or a live turn already changed.
    /// Their text becomes what was there before the agent's coming write. After a write, no
    /// checkpoint can tell their text from the agent's any more, so the turn's stops counting.
    async fn follow_person_save(&self, path: PathBuf, cx: &mut gpui::AsyncApp) {
        let (content, layers, turns) = {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            let std::collections::hash_map::Entry::Occupied(mut saves) =
                state.unfollowed.entry(path.clone())
            else {
                return;
            };
            let content = saves.get_mut().pop_front();
            if saves.get().is_empty() {
                saves.remove();
            }
            let Some(content) = content else {
                return;
            };
            let mut layers = Vec::new();
            for ((_, captured), capture) in &mut state.captures {
                if *captured == path
                    && (capture.created || capture.baseline.as_ref() != Some(&content))
                {
                    let read = capture.baseline.replace(content.clone());
                    capture.read_at_gate = capture.read_at_gate.take().or(read);
                    capture.created = false;
                    layers.push(capture.layer);
                }
            }
            let turns: Vec<TurnId> = state
                .turn_files
                .iter()
                .filter(|(turn, (_, files))| {
                    state.turns.contains_key(turn) && files.contains(&path)
                })
                .map(|(turn, _)| *turn)
                .collect();
            (content, layers, turns)
        };
        let checkpoints = self.ledger.checkpoints_unavailable().is_none();
        let ledger = self.ledger.clone();
        let checked = cx
            .background_spawn({
                let path = path.clone();
                async move {
                    for layer in layers {
                        ledger.replace_captured(layer, &content).log_err();
                    }
                    let mut checked = Vec::new();
                    for turn in turns.into_iter().filter(|_| checkpoints) {
                        match ledger.follow_person_save(turn.0, &path, &content) {
                            Ok(Some(before)) => checked.push((turn, before)),
                            Ok(None) => {}
                            Err(error) => {
                                log::error!("following a person's save: {error:#}");
                                ledger
                                    .mark_mixed(turn.0, &path, &Outsider::Person)
                                    .log_err();
                            }
                        }
                    }
                    checked
                }
            })
            .await;
        let mut state = self.state.borrow_mut();
        for (turn, before) in checked {
            state
                .checked_at_gate
                .entry((turn, path.clone()))
                .or_insert(before);
        }
    }

    async fn plan_rewind(
        &self,
        session: &SessionKey,
        to_before_turn_no: u32,
        cx: &mut gpui::AsyncApp,
    ) -> Result<RewindPlan> {
        ensure!(
            self.state.borrow().live_turn(session).is_none(),
            "the agent is still working; stop it before rewinding"
        );
        let ledger = self.ledger.clone();
        let session = session.clone();
        cx.background_spawn(async move {
            let id = session_id(&session);
            let input = ledger.rewind_input(session, &id, to_before_turn_no, &session_key)?;
            Ok(plan_rewind(input, &read_state, &|hash| {
                ledger.text_blob(&crate::ledger::BlobKey(hash.to_owned()))
            }))
        })
        .await
    }

    /// Turn a plan's files into a decision. A file that changed without the tracker hearing of it
    /// is brought up to date first, as an outside edit.
    fn rewind_decision(&self, session: &SessionKey, files: &[RewindFile]) -> Vec<PlannedFile> {
        let mut state = self.state.borrow_mut();
        let mut planned = Vec::with_capacity(files.len());
        for file in files {
            let path = &file.abs_path;
            let current = file.current.clone().unwrap_or_default();
            let stale = state
                .files
                .get(path)
                .is_some_and(|tracked| tracked.layers.current() != current);
            if stale {
                state.observe(path, file.current.is_some());
                if let Some(tracked) = state.files.get_mut(path) {
                    tracked.layers.external_edit(current.clone());
                }
                // The decision saves the file again, and is refused when that fails.
                drop(state.queue_save(&self.writes, path));
            }
            let tracked = state.files.get(path);
            let layer = tracked.and_then(|tracked| {
                tracked
                    .layers
                    .layers()
                    .iter()
                    .map(|layer| layer.id)
                    .find(|layer| {
                        tracked
                            .info
                            .get(layer)
                            .is_some_and(|info| info.session == *session)
                    })
            });
            let mut layers = tracked.map_or_else(
                || FileLayers::new(current),
                |tracked| tracked.layers.clone(),
            );
            planned.push(PlannedFile {
                path: path.clone(),
                decision: layers.rewind(
                    layer,
                    file.target.clone().unwrap_or_default(),
                    file.nothing_earlier,
                ),
                existence: Some((file.current.is_some(), file.target.is_some())),
                mode: file.mode.filter(|_| file.current.is_none()),
            });
        }
        planned
    }
}

/// What the kept copy of a displaced file holds by the time its decision is undone.
#[derive(Default)]
struct ReadBack {
    /// Its text, if something wrote to it after the decision read it.
    grown: Option<String>,
    mode: Option<u32>,
}

impl ReadBack {
    fn new((path, kept): (PathBuf, Kept)) -> (PathBuf, Self) {
        let grown = read_text(&kept.path)
            .log_err()
            .flatten()
            .filter(|text| *text != kept.read);
        let mode = std::fs::metadata(&kept.path)
            .ok()
            .and_then(|metadata| crate::checkpoints::mode_of(&metadata));
        (path, Self { grown, mode })
    }
}

/// What recording a turn's change to a file needs from memory.
struct Touch {
    turn: TurnId,
    session_id: String,
    path: PathBuf,
    /// The file as the tracker last saw it, if that was during the turn.
    seen: Option<FileState>,
    baselines: Option<Arc<TurnBaselines>>,
    person_text: Option<String>,
    /// What the gate found, if a person saved the file since.
    checked_at_gate: Option<FileState>,
    /// A person saved the file after the write was reported.
    saved_since_reported: bool,
}

impl Touch {
    /// Make sure the turn has a checkpoint of the file from before the write. `disk` is the file
    /// right before the write, when the write went through a gate.
    async fn before_write(&self, ledger: &Ledger, disk: Option<FileState>) -> Result<()> {
        let turn = self.turn.0;
        if let Some(checkpoint) = ledger.checkpoint_of(turn, &self.path)? {
            let found = disk
                .as_ref()
                .or(self.seen.as_ref())
                .and_then(FileState::hash);
            let expected = checkpoint.left_hash.unwrap_or(checkpoint.before_hash);
            if let Some(found) = found
                && found != expected
            {
                let outsider = if self.person_text.as_ref() == Some(&found) {
                    Some(Outsider::Person)
                } else {
                    ledger
                        .left_by_other_session(turn, &self.session_id, &self.path, &found)?
                        .map(Outsider::Session)
                };
                // Anything else is a command of the turn itself, such as a formatter.
                if let Some(outsider) = outsider {
                    ledger.mark_mixed(turn, &self.path, &outsider)?;
                }
            }
            return Ok(());
        }
        let start = match (&self.seen, &self.baselines) {
            (Some(seen), _) => seen.clone(),
            (None, Some(baselines)) => baselines
                .start_states(ledger, std::slice::from_ref(&self.path))
                .await?
                .remove(&self.path)
                .unwrap_or(FileState::Uncaptured(NotCapturedReason::NoEarlierCopy)),
            (None, None) => FileState::Uncaptured(NotCapturedReason::NoEarlierCopy),
        };
        let (before, unreported) = match (start, disk) {
            (
                FileState::Uncaptured(
                    NotCapturedReason::NoEarlierCopy | NotCapturedReason::TurnLimit,
                ),
                Some(disk),
            ) => (disk, false),
            // The person saved it while the turn's baselines were being read.
            (start, Some(disk))
                if start.hash() != disk.hash()
                    && disk.hash().is_some()
                    && disk.hash() == self.person_text =>
            {
                (disk, false)
            }
            (start, Some(disk)) => {
                let changed = start.hash() != disk.hash();
                (start, changed)
            }
            (start, None) => (start, false),
        };
        ledger.checkpoint_before(turn, &self.session_id, &self.path, &before, unreported)
    }

    async fn after_write(&self, ledger: &Ledger) -> Result<()> {
        self.before_write(ledger, None).await?;
        let after = read_state(&self.path)?;
        // The file still holds the person's text, so the write that is only reported now came
        // before their save.
        let replaced = self
            .checked_at_gate
            .as_ref()
            .filter(|_| after.hash() == self.person_text);
        if let Some(before) = replaced {
            ledger.replace_before(self.turn.0, &self.path, before)?;
        }
        if replaced.is_some() || self.saved_since_reported {
            ledger.mark_mixed(self.turn.0, &self.path, &Outsider::Person)?;
        }
        ledger.checkpoint_after(self.turn.0, &self.path, &after, false)
    }
}

/// Finish the checkpoints of a turn that ended: find what its commands changed, and drop the
/// files it did not change after all.
async fn settle_turn(
    ledger: &Ledger,
    turn: TurnId,
    session_id: &str,
    baselines: Option<Arc<TurnBaselines>>,
    seen: HashMap<PathBuf, FileState>,
    person_text: HashMap<PathBuf, String>,
) -> Result<HashSet<PathBuf>> {
    let known = ledger.checkpoints_of(turn.0)?;
    let (candidates, complete) = match &baselines {
        Some(baselines) => match baselines.changed_candidates().await {
            Ok(candidates) => (candidates, true),
            Err(error) => {
                log::error!("finding the files a turn's commands changed: {error:#}");
                (Vec::new(), false)
            }
        },
        None => (Vec::new(), false),
    };
    let left_by_someone_else = |path: &Path, hash: &str| -> Result<bool> {
        Ok(person_text.get(path).is_some_and(|text| text == hash)
            || ledger
                .left_by_other_session(turn.0, session_id, path, hash)?
                .is_some())
    };

    let mut settled = Vec::new();
    for (path, checkpoint) in &known {
        if checkpoint.not_captured.is_some() {
            continue;
        }
        let after =
            read_state(path).unwrap_or(FileState::Uncaptured(NotCapturedReason::Unreadable));
        let hash = after.hash();
        if hash.is_some() && hash == checkpoint.left_hash {
            continue;
        }
        if let Some(hash) = &hash
            && left_by_someone_else(path, hash)?
        {
            continue;
        }
        settled.push(SettledFile {
            path: path.clone(),
            before: None,
            after,
        });
    }

    let mut changed = Vec::new();
    for path in candidates {
        if known.contains_key(&path)
            || baselines
                .as_ref()
                .is_some_and(|baselines| baselines.is_unchanged(&path))
        {
            continue;
        }
        if changed.len() >= COMMAND_FILE_LIMIT {
            let over_limit = FileState::Uncaptured(NotCapturedReason::TurnLimit);
            settled.push(SettledFile {
                path,
                before: Some(over_limit.clone()),
                after: over_limit,
            });
            continue;
        }
        let after =
            read_state(&path).unwrap_or(FileState::Uncaptured(NotCapturedReason::Unreadable));
        if let Some(hash) = after.hash()
            && left_by_someone_else(&path, &hash)?
        {
            continue;
        }
        changed.push((path, after));
    }
    let unseen: Vec<PathBuf> = changed
        .iter()
        .map(|(path, _)| path)
        .filter(|path| !seen.contains_key(*path))
        .cloned()
        .collect();
    let mut start_states = match &baselines {
        Some(baselines) => baselines.start_states(ledger, &unseen).await?,
        None => HashMap::default(),
    };
    start_states.extend(seen);
    for (path, after) in changed {
        let before = start_states
            .remove(&path)
            .unwrap_or(FileState::Uncaptured(NotCapturedReason::NoEarlierCopy));
        let same = before.hash().is_some() && before.hash() == after.hash();
        // Links and submodules that were there all along are listed as candidates too.
        let never_a_file =
            after == FileState::Uncaptured(NotCapturedReason::NotAFile) && before.text().is_none();
        if !same && !never_a_file {
            settled.push(SettledFile {
                path,
                before: Some(before),
                after,
            });
        }
    }
    ledger.settle_turn(turn.0, session_id, &settled, complete)?;
    Ok(ledger.checkpoints_of(turn.0)?.into_keys().collect())
}

fn restore_modes(modes: &[(PathBuf, u32)], written: &[Written]) {
    #[cfg(unix)]
    for (path, mode) in modes {
        use std::os::unix::fs::PermissionsExt as _;
        let recreated = written
            .iter()
            .any(|written| written.path == *path && !written.existed && written.content.is_some());
        if recreated
            && let Err(error) =
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(*mode))
        {
            log::error!("restoring the permissions of {}: {error}", path.display());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (modes, written);
    }
}

impl ChangeTrackerBackend for DiskBackend {
    fn note_person_saved(
        &self,
        path: &Path,
        content: String,
        cx: &mut Context<AgentChangeTracker>,
    ) {
        self.note_human_edit(path, content, cx);
    }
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
        let previous = self.last_agent_write.borrow().clone();
        let hooks = self.write_hooks.borrow().clone();
        cx.spawn(async move |_, cx| {
            // The session's last turn may still be looking for what its commands changed.
            if let Some(previous) = previous {
                previous.await;
            }
            let observations = state.borrow().observations;
            let follow_ledger = ledger.clone();
            let (ledger_turn, mut baselines) = cx
                .background_spawn(async move {
                    let turn = ledger.start_turn(&stored, unix_now())?;
                    let baselines = TurnBaselines::capture(&ledger, &worktrees).await?;
                    hooks.captured();
                    anyhow::Ok((turn, baselines))
                })
                .await?;
            let mut followed = observations;
            loop {
                let (saved, now) = {
                    let state = state.borrow();
                    (state.person_saves_since(followed), state.observations)
                };
                if saved.is_empty() {
                    break;
                }
                followed = now;
                let ledger = follow_ledger.clone();
                baselines = cx
                    .background_spawn(async move {
                        for path in saved {
                            baselines.follow_person_edit(&ledger, &path)?;
                        }
                        anyhow::Ok(baselines)
                    })
                    .await?;
            }
            if baselines.over_budget {
                log::warn!(
                    "agent session {}: shadow copies passed their size limit; some files have no baseline",
                    session.label
                );
            }
            let mut state = state.borrow_mut();
            let id = TurnId(ledger_turn);
            state.turns.insert(id, (session.clone(), observations));
            state.partial.remove(&session);
            state
                .turn_baselines
                .insert(session, (id, Arc::new(baselines)));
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
        let turn = self
            .state
            .borrow()
            .live_turn(session)
            .filter(|_| self.ledger.checkpoints_unavailable().is_none());
        let handles = self.handles();
        let session = session.clone();
        self.queue(
            async move |_, cx| {
                let touch =
                    turn.and_then(|turn| handles.state.borrow_mut().touch(&session, turn, &path));
                if let Some(touch) = touch {
                    let ledger = handles.ledger.clone();
                    cx.background_spawn(async move {
                        let disk = read_state(&touch.path)?;
                        touch.before_write(&ledger, Some(disk)).await
                    })
                    .await
                    // The agent may still write: the review baseline is what gates it.
                    .log_err();
                }
                handles.capture_review_baseline(session, path, cx).await
            },
            cx,
        )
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
        let turn = self
            .state
            .borrow()
            .live_turn(&session)
            .filter(|_| self.ledger.checkpoints_unavailable().is_none());
        self.queue(
            async move |this, cx| {
                let touch = turn.and_then(|turn| {
                    let mut state = state.borrow_mut();
                    let touch = state.touch(&session, turn, &path)?;
                    Some(Touch {
                        checked_at_gate: state.checked_at_gate.remove(&(turn, path.clone())),
                        saved_since_reported: state.unfollowed.contains_key(&path),
                        ..touch
                    })
                });
                if let Some(touch) = touch {
                    cx.background_spawn({
                        let ledger = ledger.clone();
                        async move { touch.after_write(&ledger).await }
                    })
                    .await
                    .log_err();
                }
                let (capture, has_layer, baselines, tracked_current) = {
                    let mut state = state.borrow_mut();
                    let capture = state.captures.remove(&(session.clone(), path.clone()));
                    let tracked_current = state
                        .files
                        .get(&path)
                        .filter(|file| !file.layers.layers().is_empty())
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
                        state
                            .turn_baselines
                            .get(&session)
                            .map(|(_, baselines)| baselines.clone()),
                        tracked_current,
                    )
                };
                let session_name = session_id(&session);
                let written_path = path.clone();
                let (written, exists, capture) = cx
                    .background_spawn(async move {
                        let written = read_text(&written_path)?;
                        let exists = written.is_some();
                        let written = written.unwrap_or_default();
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
                                    read_at_gate: None,
                                    source: fallback.source,
                                    created: fallback.created,
                                })
                            }
                        };
                        anyhow::Ok((written, exists, capture))
                    })
                    .await?;
                let (saved, changed_row) = {
                    let mut state = state.borrow_mut();
                    let person_over = capture
                        .as_ref()
                        .and_then(|capture| state.person_over(&path, capture, &written));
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
                    let existing =
                        file.layers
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
                            match (person_over, &capture.baseline) {
                                (Some((before, saved)), _) => {
                                    file.layers
                                        .add_layer_under_person(capture.layer, before, saved)
                                }
                                // B is what the file held right before this session's first
                                // write. If the tracker last saw something else, that change
                                // came from outside.
                                (None, Some(baseline)) if file.layers.current() != baseline => {
                                    file.layers.external_edit(baseline.clone())
                                }
                                _ => {}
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
                    state.observe(&path, exists);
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
            },
            cx,
        )
        .detach_and_log_err(cx);
    }

    fn end_turn(&self, turn: TurnId, end: TurnEnd, cx: &mut Context<AgentChangeTracker>) {
        let Some((session, observations)) = self.state.borrow().turns.get(&turn).cloned() else {
            return;
        };
        let status = match end {
            TurnEnd::Done => "done",
            TurnEnd::Interrupted | TurnEnd::Crashed { .. } => "partial",
        };
        if status == "partial" {
            self.state.borrow_mut().partial.insert(session.clone());
        }
        let state = self.state.clone();
        let ledger = self.ledger.clone();
        let writes = self.writes.clone();
        // Writes reported just before the turn ended are still queued and need its baselines.
        self.queue(
            {
                let session = session.clone();
                async move |this, cx| {
                    let (baselines, seen, person_text) = {
                        let mut state = state.borrow_mut();
                        state.turns.remove(&turn);
                        let current = state
                            .turn_baselines
                            .get(&session)
                            .is_some_and(|(owner, _)| *owner == turn);
                        let baselines = if current {
                            state.captures.retain(|(owner, _), _| *owner != session);
                            state
                                .turn_baselines
                                .remove(&session)
                                .map(|(_, baselines)| baselines)
                        } else {
                            None
                        };
                        let seen: HashMap<PathBuf, FileState> = state
                            .observed
                            .keys()
                            .filter_map(|path| {
                                Some((path.clone(), state.seen_since(path, observations)?))
                            })
                            .collect();
                        state.checked_at_gate.retain(|(owner, _), _| *owner != turn);
                        let person_text = state
                            .person_text
                            .iter()
                            .map(|(path, save)| (path.clone(), save.hash.clone()))
                            .collect();
                        (baselines, seen, person_text)
                    };
                    let session_name = session_id(&session);
                    if ledger.checkpoints_unavailable().is_none() {
                        let files = cx
                            .background_spawn({
                                let session_name = session_name.clone();
                                async move {
                                    settle_turn(
                                        &ledger,
                                        turn,
                                        &session_name,
                                        baselines,
                                        seen,
                                        person_text,
                                    )
                                    .await
                                }
                            })
                            .await
                            .log_err();
                        if let Some(files) = files {
                            state
                                .borrow_mut()
                                .turn_files
                                .insert(turn, (session.clone(), files));
                        }
                    }
                    writes.unbounded_send(LedgerWrite::EndTurn {
                        turn: turn.0,
                        session: session_name,
                        status,
                    })?;
                    this.update(cx, |_, cx| cx.emit(ChangeEvent::TurnsChanged { session }))?;
                    Ok(())
                }
            },
            cx,
        )
        .detach_and_log_err(cx);
        let summary = self.session_summary(&session, cx);
        cx.emit(summary);
        cx.notify();
    }

    fn hunks(&self, filter: HunkFilter, cx: &App) -> Vec<AgentHunk> {
        let state = self.state.borrow();
        let mut hunks = Vec::new();
        let turn = match &filter {
            HunkFilter::Turn(turn) => match state.turn_files.get(turn) {
                Some(turn) => Some(turn),
                None => return hunks,
            },
            _ => None,
        };
        for (path, file) in &state.files {
            if turn.is_some_and(|(_, files)| !files.contains(path)) {
                continue;
            }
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
                HunkFilter::Turn(_) => turn.is_some_and(|(session, _)| hunk.session == *session),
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

    fn without(&self, ids: &[HunkId]) -> Result<Vec<FileWithout>> {
        let places = self.locate(ids)?;
        self.ensure_rejectable(&places)?;
        let files = self.plan(&places, |layers, layer, indices| {
            layers.reject(layer, indices)
        })?;
        let state = self.state.borrow();
        Ok(files
            .into_iter()
            .map(|file| {
                let after = file.decision.after;
                FileWithout {
                    text: (!state.leaves_no_file(&file.path, &after))
                        .then(|| after.current().to_owned()),
                    abs_path: file.path,
                }
            })
            .collect())
    }

    fn unfinished_elsewhere(&self, session: &SessionKey, cx: &App) -> Vec<AgentHunk> {
        let working: HashSet<SessionKey> = self
            .state
            .borrow()
            .turns
            .values()
            .map(|(owner, _)| owner.clone())
            .filter(|owner| owner != session)
            .collect();
        if working.is_empty() {
            return Vec::new();
        }
        self.hunks(HunkFilter::PendingOnly, cx)
            .into_iter()
            .filter(|hunk| working.contains(&hunk.session))
            .collect()
    }

    fn turn_start(&self, turn: TurnId, cx: &App) -> Task<Result<TurnStart>> {
        self.query(cx, move |ledger| ledger.turn_start(turn))
    }

    fn explain_reject(
        &self,
        decision: DecisionId,
        hunk: HunkId,
        reason: String,
        cx: &App,
    ) -> Task<Result<()>> {
        let key = DecisionKey::new(&self.run, decision);
        self.query(cx, move |ledger| {
            ledger.explain_decided(&key, hunk, &reason)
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
        let decided = self.decided(ids, &places, Verdict::Accepted);
        let files = self.plan(&places, |layers, layer, indices| {
            layers.accept(layer, indices)
        })?;
        // Accept never changes a file's text, so it needs no disk write and completes now.
        let id = self.state.borrow_mut().commit(&self.saver, epoch, &files)?;
        self.remember_decided(id, decided, cx).detach();
        cx.emit(ChangeEvent::DecisionApplied { id });
        self.emit_changed(files.into_iter().map(|file| file.path).collect(), cx);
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
            let files = self.plan(&places, |layers, layer, indices| {
                layers.reject(layer, indices)
            })?;
            Ok((files, self.decided(ids, &places, Verdict::Rejected)))
        })();
        match planned {
            Ok((files, decided)) => {
                let applied = self.handles().apply(Some(epoch), files, None, "reject", cx);
                self.remember_rejected(applied, decided, cx)
            }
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
            let files = self.plan(&places, |layers, layer, indices| {
                let index = indices.first().copied().context("no hunk given")?;
                layers.resolve(layer, index, how)
            })?;
            // Keeping their own text is not a verdict on the agent's, which it no longer shows.
            let decided = match how {
                Resolution::RestoreBaseline => self.decided(&[id], &places, Verdict::Rejected),
                Resolution::KeepMine | Resolution::TakeAgent => Vec::new(),
            };
            Ok((files, decided))
        })();
        match planned {
            Ok((files, decided)) => {
                let applied = self
                    .handles()
                    .apply(Some(epoch), files, None, "resolve", cx);
                self.remember_rejected(applied, decided, cx)
            }
            Err(error) => Task::ready(Err(error)),
        }
    }

    fn undo(&self, id: DecisionId, cx: &mut Context<AgentChangeTracker>) -> Task<Result<()>> {
        let task = self.handles().undo(id, cx);
        let ledger = self.ledger.clone();
        let key = DecisionKey::new(&self.run, id);
        cx.background_spawn(async move {
            task.await?;
            ledger.forget_decided(&key).log_err();
            Ok(())
        })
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

    fn checkpoints_unavailable(&self, _cx: &App) -> Option<gpui::SharedString> {
        self.ledger
            .checkpoints_unavailable()
            .map(|error| error.to_owned().into())
    }

    fn ledger(&self) -> Option<Arc<Ledger>> {
        Some(self.ledger.clone())
    }

    fn rewind_plan(
        &self,
        session: &SessionKey,
        to_before_turn_no: u32,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<RewindPlan>> {
        let handles = self.handles();
        let session = session.clone();
        self.queue(
            async move |_, cx| handles.plan_rewind(&session, to_before_turn_no, cx).await,
            cx,
        )
    }

    fn rewind(
        &self,
        plan: RewindPlan,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<RewindOutcome>> {
        let handles = self.handles();
        self.queue(
            async move |this, cx| {
                ensure!(!plan.restore.is_empty(), "there is no file to rewind");
                let now = handles
                    .plan_rewind(&plan.session, plan.to_before_turn_no, cx)
                    .await?;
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
                let decision = this
                    .update(cx, |_, cx| {
                        let epoch = {
                            let mut state = handles.state.borrow_mut();
                            let epoch = ReviewEpoch(state.next_epoch);
                            state.next_epoch += 1;
                            state.epochs.insert(epoch, plan.session.clone());
                            epoch
                        };
                        let files = handles.rewind_decision(&plan.session, &plan.restore);
                        handles.apply(Some(epoch), files, None, "rewind", cx)
                    })?
                    .await?;
                Ok(RewindOutcome {
                    decision,
                    files: plan.restore.into_iter().map(|file| file.abs_path).collect(),
                })
            },
            cx,
        )
    }

    fn record_turn(
        &self,
        turn: TurnId,
        record: agent_spi::TurnRecord,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<()>> {
        let saved = self.query(cx, move |ledger| ledger.record_turn(turn.0, &record));
        self.announce_turn(turn, saved, cx)
    }

    fn describe_turn(
        &self,
        turn: TurnId,
        prompt: crate::TurnPrompt,
        cx: &mut Context<AgentChangeTracker>,
    ) -> Task<Result<()>> {
        let saved = self.query(cx, move |ledger| ledger.describe_turn(turn.0, &prompt));
        self.announce_turn(turn, saved, cx)
    }

    fn turn_records(&self, session: &SessionKey, cx: &App) -> Task<Result<Vec<StoredTurnRecord>>> {
        let session = session_id(session);
        self.query(cx, move |ledger| ledger.turn_records(&session))
    }

    fn turns(&self, session: &SessionKey, cx: &App) -> Task<Result<Vec<TurnSummary>>> {
        let session = session_id(session);
        self.query(cx, move |ledger| ledger.turns(&session))
    }

    fn piece_stats(&self, model: Option<String>, cx: &App) -> Task<Result<Vec<PieceStats>>> {
        self.query(cx, move |ledger| ledger.piece_stats(model.as_deref()))
    }

    fn add_note(&self, note: NewNote, cx: &App) -> Task<Result<NoteId>> {
        self.query(cx, move |ledger| ledger.add_note(&note, unix_now()))
    }

    fn notes_for_symbol(
        &self,
        project_root: &Path,
        abs_path: &Path,
        symbol_path: &str,
        current_text: &str,
        cx: &App,
    ) -> Task<Result<Vec<OverlayNote>>> {
        let project_root = project_root.to_path_buf();
        let symbol_path = symbol_path.to_owned();
        let abs_path = abs_path.to_path_buf();
        let current_text = current_text.to_owned();
        self.query(cx, move |ledger| {
            ledger.notes_for_symbol(&project_root, &abs_path, &symbol_path, &current_text)
        })
    }

    fn notes_for_project(&self, project_root: &Path, cx: &App) -> Task<Result<Vec<OverlayNote>>> {
        let project_root = project_root.to_path_buf();
        self.query(cx, move |ledger| ledger.notes_for_project(&project_root))
    }

    fn forget_note(&self, id: NoteId, cx: &App) -> Task<Result<()>> {
        self.query(cx, move |ledger| ledger.forget_note(id, unix_now()))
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
    /// After a gate or a starting turn read what files hold, before the tracker knows it.
    pub after_capture: Option<Box<dyn Fn() + Send + Sync>>,
    /// Act as if the file system had no atomic exchange.
    pub no_exchange: bool,
    /// Make syncing the directory of a kept file fail.
    pub fail_kept_sync: bool,
}

impl WriteHooks {
    fn captured(&self) {
        if let Some(after_capture) = &self.after_capture {
            after_capture();
        }
    }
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
    /// The file that stopped the decision, and any that could not be put back after it.
    pub failed: Vec<(PathBuf, String)>,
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
                done.failed.push((path, format!("{error:#}")));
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
                            log::error!("putting back {}: {error:#}", written.display());
                            done.failed.push((
                                written,
                                format!("was already written and could not be put back: {error:#}"),
                            ));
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

pub(crate) fn session_id(session: &SessionKey) -> String {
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
