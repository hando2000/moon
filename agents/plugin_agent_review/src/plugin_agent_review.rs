mod checks_dialog;
mod editor_hunks;
mod markers;
mod reading;
mod review_panel;
pub mod review_scene;
mod rewind_dialog;
mod rules_dialog;
mod verifier;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use agent_changes::{
    AGENT_CHANGES_SERVICE, AgentChangeTracker, AgentHunk, AgentWriteLocation, ChangeEvent,
    DecisionId, HunkFilter, HunkId, HunkStatus, SessionKey, agent_changes,
};
use anyhow::Result;
use editor::Editor;
use editor::hunk_source::{AGENT_HUNK_KEY_CONTEXT, set_hunk_presented_hook};
use editor_hunks::{
    decide_all, decide_one, hunk_at_cursor, install_editor, pending_in_active_buffer,
    select_adjacent, with_focused_editor,
};
use gpui::{App, AppContext as _, Entity, Subscription, Task, WeakEntity};
use language::{BufferEditSource, BufferEvent};
use moon_actions::agent_review::{
    AcceptAll, AcceptHunk, NextHunk, OpenReview, PrevHunk, RejectAll, RejectHunk, UndoDecision,
};
use moon_kernel::{KernelError, Plugin, PluginContext, PluginId, PluginManifest};
use project::{
    ProjectPath,
    buffer_store::{BufferStore, BufferStoreEvent},
};
use smallvec::SmallVec;
use text::Anchor;
use workspace_spi::{
    FormatDecision, GuardBlock, Notice, NoticeAction, NoticeActionStyle, NoticeKind, NoticeSource,
};

use crate::markers::marker_for;

gpui::actions!(
    agent_review,
    [
        /// Shows the changes of the turn before this one.
        PrevTurn,
        /// Shows the changes of the turn after this one.
        NextTurn,
        /// Takes the last rewind back.
        UndoRewind,
    ]
);

pub const HUNK_LATENCY_SPAN: &str = "agent.hunk_latency";
/// The ledger keeps no copies of larger files.
const PERSON_EDIT_LIMIT_BYTES: usize = 2 * 1024 * 1024;
/// How long decided sessions are kept, and how large the ledger's copies may grow (ADR Q11).
#[cfg(not(test))]
const KEEP_REVIEWED_SECONDS: i64 = 7 * 24 * 60 * 60;
#[cfg(not(test))]
const MAX_LEDGER_BYTES: u64 = 500 * 1024 * 1024;
const REVIEW_PLUGIN_ID: PluginId = PluginId::new_static("moon.agent.review");
use crate::review_scene::UNDO_WINDOW;

#[derive(Clone)]
pub(crate) struct ShownHunk {
    pub id: HunkId,
    pub session: SessionKey,
    pub path: ProjectPath,
    pub range: Range<Anchor>,
    pub buffer_id: text::BufferId,
    pub status: HunkStatus,
    pub additions: u32,
    pub deletions: u32,
    pub ordinal: usize,
    pub total: usize,
}

#[derive(Clone)]
struct LastReject {
    decision: DecisionId,
    notice: workspace_spi::NoticeId,
}

#[derive(Clone, Copy)]
pub(crate) struct Fade {
    pub started: Instant,
    pub duration: Duration,
}

#[derive(Default)]
pub(crate) struct ReviewState {
    pub(crate) glow_started: HashMap<HunkId, Instant>,
    pub(crate) known_hunks: HashSet<HunkId>,
    pub(crate) fades: HashMap<HunkId, Fade>,
    pub(crate) shown: Vec<ShownHunk>,
    pending_latency: HashMap<ProjectPath, Instant>,
    pub(crate) cursor_writes: HashMap<ProjectPath, AgentWriteLocation>,
    editors: Vec<WeakEntity<Editor>>,
    installs: Vec<Subscription>,
    background: Vec<Task<()>>,
    last_reject: Option<LastReject>,
    pub(crate) last_rewind: Option<rewind_dialog::LastRewind>,
    pub(crate) verifier: Option<WeakEntity<verifier::Verifier>>,
    pub(crate) signals: RefCell<verifier::SignalCache>,
    #[cfg(test)]
    samples: Vec<Duration>,
    #[cfg(test)]
    test_backend: Option<Rc<agent_changes::in_memory::InMemoryBackend>>,
}

thread_local! {
    static ACTIONS_INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static REVIEW: RefCell<Option<Rc<RefCell<ReviewState>>>> = const { RefCell::new(None) };
}

pub(crate) fn review_state() -> Option<Rc<RefCell<ReviewState>>> {
    REVIEW.with(|slot| slot.borrow().clone())
}

fn set_review(state: Option<Rc<RefCell<ReviewState>>>) {
    REVIEW.with(|slot| *slot.borrow_mut() = state);
}

pub(crate) fn schedule_editor_notify(cx: &mut App) {
    notify_changed_files(None, cx);
}

fn notify_changed_files(paths: Option<Vec<ProjectPath>>, cx: &mut App) {
    cx.defer(move |cx| {
        let Some(state) = review_state() else {
            return;
        };
        let editors: Vec<_> = {
            let mut state = state.borrow_mut();
            state.editors.retain(|editor| editor.upgrade().is_some());
            state
                .editors
                .iter()
                .filter_map(WeakEntity::upgrade)
                .collect()
        };
        for editor in editors {
            if let Some(paths) = &paths {
                if !editor
                    .read(cx)
                    .buffer()
                    .read(cx)
                    .all_buffers_iter()
                    .any(|buffer| {
                        editor_hunks::project_path_of(&buffer, cx)
                            .is_some_and(|path| paths.contains(&path))
                    })
                {
                    continue;
                }
            }
            editor.update(cx, |_, cx| cx.notify());
        }
    });
}

pub fn init(cx: &mut App) -> Result<()> {
    let kernel = moon_kernel::init(cx);
    if kernel.is_active(&REVIEW_PLUGIN_ID) {
        return Ok(());
    }
    match kernel.register(ReviewPlugin) {
        Ok(()) | Err(KernelError::DuplicatePlugin { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    kernel.activate_plugin(&REVIEW_PLUGIN_ID, cx)?;
    Ok(())
}

struct ReviewPlugin;

impl Plugin for ReviewPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(REVIEW_PLUGIN_ID, "Agent Review".into())
            .provides_foreground(&AGENT_CHANGES_SERVICE)
    }

    fn activate(&self, context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
        let state = Rc::new(RefCell::new(ReviewState::default()));
        set_review(Some(state.clone()));
        let retained = state.clone();
        context.effects().effect(move |cx| {
            set_hunk_presented_hook(None);
            let notices = {
                let mut state = retained.borrow_mut();
                let notices = [
                    state.last_reject.take().map(|last| last.notice),
                    state.last_rewind.take().map(|last| last.notice),
                ];
                state.background.clear();
                state.installs.clear();
                state.editors.clear();
                state.verifier = None;
                notices
            };
            for notice in notices.into_iter().flatten() {
                workspace_spi::retract_notice(cx, notice);
            }
            set_review(None);
        });

        #[cfg(not(test))]
        {
            let projects = observe_projects(cx);
            context.effects().retain_subscription(projects);
        }
        let tracker = open_tracker(&state, cx)?;
        let cursor_events = cx.subscribe(&tracker, |_tracker, event: &AgentWriteLocation, cx| {
            if let Some(state) = review_state() {
                state
                    .borrow_mut()
                    .cursor_writes
                    .insert(event.path.clone(), event.clone());
            }
            let path = event.path.clone();
            let at = event.at;
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(editor::hunk_source::AGENT_CURSOR_LIFETIME)
                    .await;
                cx.update(|cx| {
                    if let Some(state) = review_state() {
                        let mut state = state.borrow_mut();
                        if state
                            .cursor_writes
                            .get(&path)
                            .is_some_and(|write| write.at == at)
                        {
                            state.cursor_writes.remove(&path);
                            drop(state);
                            notify_changed_files(Some(vec![path]), cx);
                        }
                    }
                });
            })
            .detach();
        });
        context.effects().retain_subscription(cursor_events);
        let events = cx.subscribe(&tracker, |_tracker, event, cx| match event {
            ChangeEvent::WriteObserved { path, at, .. } => {
                if let Some(tracker) = agent_changes(cx) {
                    let hunks = tracker.read(cx).hunks(HunkFilter::Path(path.clone()), cx);
                    if let Some(state) = review_state() {
                        let mut state = state.borrow_mut();
                        state.pending_latency.insert(path.clone(), *at);
                        note_new_hunks(&mut state, &hunks, *at);
                    }
                }
                notify_changed_files(Some(vec![path.clone()]), cx);
            }
            ChangeEvent::HunksChanged { paths } => {
                workspace_spi::notify_file_markers_changed(paths.clone(), cx);
                notify_changed_files(Some(paths.to_vec()), cx);
            }
            ChangeEvent::DecisionApplied { .. }
            | ChangeEvent::SessionSummary { .. }
            | ChangeEvent::TurnsChanged { .. }
            | ChangeEvent::SaveFailed { .. }
            | ChangeEvent::KeptFileNeedsAttention { .. } => {}
        });
        context.effects().retain_subscription(events);
        context.provide_foreground(&AGENT_CHANGES_SERVICE, tracker.clone())?;
        match open_verifier(&tracker, cx) {
            Ok(verifier) => {
                let events = cx.subscribe(&tracker, {
                    let verifier = verifier.clone();
                    move |_, event, cx| {
                        verifier.update(cx, |verifier, cx| verifier.tracker_changed(event, cx))
                    }
                });
                context.effects().retain_subscription(events);
                let opened = verifier.clone();
                let projects = cx.observe_new::<project::Project>(move |_, _, cx| {
                    let project = cx.weak_entity();
                    opened.update(cx, |verifier, _| verifier.add_project(project));
                });
                context.effects().retain_subscription(projects);
                #[cfg(not(test))]
                verifier::clean_up_copies_daily(&verifier, cx);
                state.borrow_mut().verifier = Some(verifier.downgrade());
            }
            // Review works without it.
            Err(error) => log::error!("agents' changes can't be checked: {error:#}"),
        }
        review_panel::register(context.effects(), cx);

        workspace_spi::register_commit_guard(context.effects(), cx, |paths, cx| {
            let hunks = unreviewed_hunks(paths, cx);
            if hunks.is_empty() {
                return None;
            }
            let files = hunks
                .iter()
                .map(|hunk| hunk.path.clone())
                .collect::<HashSet<_>>()
                .len();
            let close = hunks
                .iter()
                .filter(|hunk| verifier::assess(hunk, cx).attention == reading::Attention::Close)
                .count();
            Some(GuardBlock {
                title: ui_text::text!(
                    id = "review.commit_guard.title",
                    "Review agent changes before committing"
                ),
                detail: if close == 0 {
                    ui_text::text!(
                        id = "review.commit_guard.detail",
                        "{count} unreviewed agent changes across {files} files.",
                        count = hunks.len(),
                        files = files
                    )
                } else {
                    ui_text::text!(
                        id = "review.commit_guard.detail_close",
                        "{count} unreviewed agent changes across {files} files, {close} of them worth reading closely.",
                        count = hunks.len(),
                        files = files,
                        close = close
                    )
                },
                primary: Box::new(OpenReview { session_id: None }),
            })
        });
        workspace_spi::register_format_guard(context.effects(), cx, |path, cx| {
            if unreviewed_hunks(std::slice::from_ref(path), cx).is_empty() {
                FormatDecision::Allow
            } else {
                FormatDecision::Skip {
                    reason: ui_text::text!(
                        id = "review.format_guard.reason",
                        "Agent changes are pending review."
                    ),
                }
            }
        });

        workspace_spi::register_file_marker_provider(context.effects(), cx, |path, cx| {
            let tracker = agent_changes(cx)?;
            let hunks = tracker
                .read(cx)
                .hunks(agent_changes::HunkFilter::Path(path.clone()), cx);
            let registry = agent_spi::agent_registry(cx);
            marker_for(&hunks, |provider| registry.display_name(provider))
        });

        let buffers = cx.observe_new::<BufferStore>(|_, _, cx| {
            cx.subscribe(&cx.entity(), |_, _, event, cx| {
                if let BufferStoreEvent::BufferAdded(buffer) = event {
                    watch_person_saves(buffer, cx);
                }
            })
            .detach();
        });
        context.effects().retain_subscription(buffers);
        let editors = cx.observe_new::<Editor>(|editor, _, cx| install_editor(editor, cx));
        context.effects().retain_subscription(editors);
        install_actions(cx);
        seed_known_hunks(cx);
        set_hunk_presented_hook(Some(Rc::new(|range| record_presented(range))));
        Ok(())
    }
}

fn watch_person_saves(buffer: &Entity<language::Buffer>, cx: &mut App) {
    // The buffer's version after each edit of the person's that the ledger has not been told of.
    // They can type while a save is running, so one save does not always cover every edit.
    let mut unnoted = Vec::new();
    cx.subscribe(buffer, move |buffer, event, cx| match event {
        BufferEvent::Edited {
            source: BufferEditSource::User,
        } => unnoted.push(buffer.read(cx).version()),
        BufferEvent::Reloaded => unnoted.clear(),
        BufferEvent::Saved => {
            let saved = buffer.read(cx).saved_version().clone();
            if unnoted.iter().any(|edit| saved.observed_all(edit)) && note_person_saved(&buffer, cx)
            {
                unnoted.retain(|edit| !saved.observed_all(edit));
            }
        }
        _ => {}
    })
    .detach();
}

/// Tells the ledger about a person's own edit, so that neither review nor rewind takes it for
/// the agent's. Returns whether the ledger was told.
fn note_person_saved(buffer: &Entity<language::Buffer>, cx: &mut App) -> bool {
    let Some(tracker) = agent_changes(cx) else {
        return false;
    };
    let (path, content) = {
        let buffer = buffer.read(cx);
        let Some(file) = buffer.file().and_then(|file| file.as_local()) else {
            return false;
        };
        // What was saved, which is not what the buffer holds if the person kept typing.
        let saved = buffer.rope_for_version(buffer.saved_version());
        if saved.len() > PERSON_EDIT_LIMIT_BYTES {
            return false;
        }
        let mut content = saved.to_string();
        if buffer.line_ending() == language::LineEnding::Windows {
            content = content.replace('\n', "\r\n");
        }
        (file.abs_path(cx), content)
    };
    tracker.update(cx, |tracker, cx| {
        tracker.note_person_saved(&path, content, cx)
    });
    true
}

fn unreviewed_hunks(paths: &[ProjectPath], cx: &App) -> Vec<AgentHunk> {
    let Some(tracker) = agent_changes(cx) else {
        return Vec::new();
    };
    let tracker = tracker.read(cx);
    let mut seen = HashSet::new();
    paths
        .iter()
        .flat_map(|path| tracker.hunks(HunkFilter::Path(path.clone()), cx))
        .filter(|hunk| {
            matches!(
                hunk.status,
                HunkStatus::Pending | HunkStatus::Conflicted { .. }
            ) && seen.insert(hunk.id)
        })
        .collect()
}

fn seed_known_hunks(cx: &App) {
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    let Some(state) = review_state() else {
        return;
    };
    let hunks = tracker.read(cx).hunks(HunkFilter::Project, cx);
    let mut state = state.borrow_mut();
    for hunk in hunks {
        state.known_hunks.insert(hunk.id);
    }
}

pub(crate) fn note_new_hunks(state: &mut ReviewState, hunks: &[AgentHunk], at: Instant) {
    for hunk in hunks {
        if state.known_hunks.insert(hunk.id) && matches!(hunk.status, HunkStatus::Pending) {
            state.glow_started.insert(hunk.id, at);
        }
    }
}

fn record_presented(range: &Range<Anchor>) {
    let Some(state) = review_state() else {
        return;
    };
    let path = {
        let state = state.borrow();
        state
            .shown
            .iter()
            .find(|entry| entry.range == *range)
            .map(|entry| entry.path.clone())
    };
    let Some(path) = path else {
        return;
    };
    let mut state = state.borrow_mut();
    let Some(at) = state.pending_latency.remove(&path) else {
        return;
    };
    let duration = at.elapsed();
    #[cfg(test)]
    state.samples.push(duration);
    moon_metrics::record_latency(HUNK_LATENCY_SPAN, duration, &[]);
}

pub(crate) fn present_hunk_diff(session: &SessionKey, cx: &mut App) {
    cx.dispatch_action(&OpenReview {
        session_id: Some(session.session_id.to_string()),
    });
}

fn remember_task(task: Task<()>) {
    if let Some(state) = review_state() {
        state.borrow_mut().background.push(task);
    }
}

pub(crate) fn watch_reject(task: Task<Result<DecisionId>>, cx: &mut App) {
    watch_reject_with(task, cx, |_, _| {});
}

pub(crate) fn watch_reject_with(
    task: Task<Result<DecisionId>>,
    cx: &mut App,
    on_success: impl FnOnce(DecisionId, &mut App) + 'static,
) {
    let follow = cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            match result {
                Ok(id) => {
                    offer_undo(id, cx);
                    on_success(id, cx);
                }
                Err(error) => log::error!("reject hunk failed: {error:#}"),
            }
            schedule_editor_notify(cx);
        });
    });
    remember_task(follow);
}

pub(crate) fn watch_resolve(task: Task<Result<DecisionId>>, cx: &mut App) {
    watch_resolve_with(task, cx, |_, _| {});
}

pub(crate) fn watch_resolve_with(
    task: Task<Result<DecisionId>>,
    cx: &mut App,
    on_success: impl FnOnce(DecisionId, &mut App) + 'static,
) {
    let follow = cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| match result {
            Ok(id) => on_success(id, cx),
            Err(error) => log::error!("resolve hunk failed: {error:#}"),
        });
        cx.update(schedule_editor_notify);
    });
    remember_task(follow);
}

fn offer_undo(id: DecisionId, cx: &mut App) {
    if let Some(previous) = review_state().and_then(|state| state.borrow_mut().last_reject.take()) {
        workspace_spi::retract_notice(cx, previous.notice);
    }
    let mut actions = SmallVec::new();
    actions.push(NoticeAction {
        label: "Undo".into(),
        action: Box::new(UndoDecision),
        style: NoticeActionStyle::PrimaryHuman,
        keybinding_context: Some(AGENT_HUNK_KEY_CONTEXT),
    });
    let notice = workspace_spi::post_notice(
        cx,
        Notice {
            source: NoticeSource::Moon,
            kind: NoticeKind::Info,
            title: ui_text::text!(id = "toast.reject.undo", "Change rejected"),
            body: None,
            actions,
            dedupe_key: Some("agent.hunk.undo".into()),
            target: None,
            created_at: Instant::now(),
        },
    );
    if let Some(state) = review_state() {
        state.borrow_mut().last_reject = Some(LastReject {
            decision: id,
            notice,
        });
    }
    let retract = cx.spawn(async move |cx| {
        cx.background_executor().timer(UNDO_WINDOW).await;
        cx.update(|cx| {
            workspace_spi::retract_notice(cx, notice);
            if let Some(state) = review_state() {
                let mut state = state.borrow_mut();
                if state
                    .last_reject
                    .as_ref()
                    .is_some_and(|last| last.notice == notice)
                {
                    state.last_reject = None;
                }
            }
        });
    });
    remember_task(retract);
}

fn undo_rejected_hunk(cx: &mut App) {
    let Some(last) = review_state().and_then(|state| state.borrow().last_reject.clone()) else {
        return;
    };
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    let task = tracker.update(cx, |tracker, cx| tracker.undo(last.decision, cx));
    let follow = cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            match result {
                Ok(()) => {
                    let id = last.decision;
                    workspace_spi::retract_notice(cx, last.notice);
                    if let Some(state) = review_state() {
                        let mut state = state.borrow_mut();
                        if state
                            .last_reject
                            .as_ref()
                            .is_some_and(|entry| entry.decision == id)
                        {
                            state.last_reject = None;
                        }
                    }
                }
                Err(error) => log::error!("undo hunk failed: {error:#}"),
            }
            schedule_editor_notify(cx);
        });
    });
    remember_task(follow);
}

fn open_tracker(
    state: &Rc<RefCell<ReviewState>>,
    cx: &mut App,
) -> Result<Entity<AgentChangeTracker>> {
    #[cfg(test)]
    {
        let backend = Rc::new(agent_changes::in_memory::InMemoryBackend::default());
        state.borrow_mut().test_backend = Some(backend.clone());
        Ok(cx.new(|_| AgentChangeTracker::new(backend)))
    }
    #[cfg(not(test))]
    {
        let _ = state;
        open_disk_tracker(cx)
    }
}

fn open_verifier(
    tracker: &Entity<AgentChangeTracker>,
    cx: &mut App,
) -> Result<Entity<verifier::Verifier>> {
    #[cfg(test)]
    let (data, run) = (
        // Tests that check something replace the verifier with one of their own.
        tempfile::tempdir()?.keep(),
        verifier::tests::unconfined(),
    );
    #[cfg(not(test))]
    let (data, run) = (paths::data_dir().clone(), agent_evidence::sandboxed());
    let store = std::sync::Arc::new(agent_evidence::EvidenceStore::open(
        &agent_evidence::database_path(&data),
    )?);
    let ledger = tracker.read(cx).ledger();
    let copies = data.join("agent-checks");
    Ok(cx.new(|cx| verifier::Verifier::new(store, ledger, copies, run, cx)))
}

fn install_actions(cx: &mut App) {
    // App-level action handlers cannot be unregistered, so they are installed once per thread
    // and do nothing while the plugin is inactive (`agent_changes` is gone then).
    if ACTIONS_INSTALLED.with(|installed| installed.replace(true)) {
        return;
    }
    cx.on_action(|_: &AcceptHunk, cx| act_one(true, cx));
    cx.on_action(|_: &RejectHunk, cx| act_one(false, cx));
    cx.on_action(|_: &AcceptAll, cx| act_all(true, cx));
    cx.on_action(|_: &RejectAll, cx| act_all(false, cx));
    cx.on_action(|_: &NextHunk, cx| act_move(true, cx));
    cx.on_action(|_: &PrevHunk, cx| act_move(false, cx));
    cx.on_action(|_: &UndoDecision, cx| undo_rejected_hunk(cx));
    cx.on_action(|_: &UndoRewind, cx| rewind_dialog::undo_last_rewind(cx));
}

fn act_one(accept: bool, cx: &mut App) {
    if agent_changes(cx).is_none() {
        return;
    }
    with_focused_editor(cx, |editor, _window, cx| {
        let hunk = editor.update(cx, |editor, cx| hunk_at_cursor(editor, cx));
        if let Some(hunk) = hunk {
            decide_one(&hunk.session, hunk.id, &hunk.status, accept, cx);
        }
    });
}

fn act_all(accept: bool, cx: &mut App) {
    if agent_changes(cx).is_none() {
        return;
    }
    with_focused_editor(cx, |editor, window, cx| {
        let hunks = editor.update(cx, |editor, cx| pending_in_active_buffer(editor, cx));
        if !accept && editor_hunks::reject_spans_files(&hunks, cx) {
            editor_hunks::confirm_reject_all(&hunks, window, cx);
            return;
        }
        decide_all(&hunks, accept, cx);
    });
}

fn act_move(forward: bool, cx: &mut App) {
    if agent_changes(cx).is_none() {
        return;
    }
    with_focused_editor(cx, |editor, window, cx| {
        editor.update(cx, |editor, cx| {
            select_adjacent(editor, forward, window, cx);
        });
    });
}

#[cfg(not(test))]
fn observe_projects(cx: &mut App) -> Subscription {
    let projects = Rc::new(RefCell::new(Vec::<WeakEntity<project::Project>>::new()));
    let observed = projects.clone();
    let subscription = cx.observe_new::<project::Project>(move |_project, _, cx| {
        observed.borrow_mut().push(cx.weak_entity());
    });
    set_project_paths(projects);
    subscription
}

#[cfg(not(test))]
fn open_disk_tracker(cx: &mut App) -> Result<Entity<AgentChangeTracker>> {
    use std::sync::Arc;

    use agent_changes::disk_backend::{DiskBackend, PathResolver};
    use agent_changes::ledger::Ledger;

    // Opened during activation so a CLI agent cannot write before the tracker exists.
    let root = paths::data_dir().join("agent-changes");
    let ledger = Arc::new(Ledger::open(root)?);
    let restored = DiskBackend::load(&ledger)?;
    let resolver: Rc<dyn PathResolver> = project_paths();
    let backend = Rc::new(DiskBackend::new(ledger, restored, resolver, cx)?);
    let tracker = cx.new(|_| AgentChangeTracker::new(backend.clone()));
    clean_up_daily(Rc::downgrade(&backend), tracker.downgrade(), cx);
    Ok(tracker)
}

/// Drops what the ledger no longer needs, first when startup is over and then once a day.
#[cfg(not(test))]
fn clean_up_daily(
    backend: std::rc::Weak<agent_changes::disk_backend::DiskBackend>,
    tracker: WeakEntity<AgentChangeTracker>,
    cx: &App,
) {
    cx.spawn(async move |cx| {
        let mut wait = Duration::from_secs(60);
        loop {
            cx.background_executor().timer(wait).await;
            wait = Duration::from_secs(24 * 60 * 60);
            let Some(backend) = backend.upgrade() else {
                return;
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs() as i64);
            let Ok(cleanup) = tracker.update(cx, |_, cx| {
                backend.collect_garbage(now, KEEP_REVIEWED_SECONDS, MAX_LEDGER_BYTES, cx)
            }) else {
                return;
            };
            drop(backend);
            if let Err(error) = cleanup.await {
                log::error!("could not clean up the agent change ledger: {error:#}");
            }
            let targets = cx.background_spawn(async {
                agent_sandbox::AgentTargets::default().remove_unused(std::time::SystemTime::now())
            });
            if let Err(error) = targets.await {
                log::error!("could not clean up what sandboxed commands built: {error:#}");
            }
        }
    })
    .detach();
}

#[cfg(not(test))]
struct ProjectPaths {
    projects: Rc<RefCell<Vec<WeakEntity<project::Project>>>>,
}

#[cfg(not(test))]
fn project_paths() -> Rc<ProjectPaths> {
    PROJECTS.with(|slot| {
        slot.borrow().clone().unwrap_or_else(|| {
            Rc::new(ProjectPaths {
                projects: Rc::new(RefCell::new(Vec::new())),
            })
        })
    })
}

#[cfg(not(test))]
fn set_project_paths(projects: Rc<RefCell<Vec<WeakEntity<project::Project>>>>) {
    PROJECTS.with(|slot| {
        *slot.borrow_mut() = Some(Rc::new(ProjectPaths { projects }));
    });
}

#[cfg(not(test))]
thread_local! {
    static PROJECTS: RefCell<Option<Rc<ProjectPaths>>> = const { RefCell::new(None) };
}

#[cfg(not(test))]
impl agent_changes::disk_backend::PathResolver for ProjectPaths {
    fn project_path(&self, abs_path: &std::path::Path, cx: &App) -> Option<ProjectPath> {
        let projects = self.projects.borrow().clone();
        for project in projects {
            let Some(project) = project.upgrade() else {
                continue;
            };
            let Some((worktree, relative)) = project.read(cx).find_worktree(abs_path, cx) else {
                continue;
            };
            return Some(ProjectPath {
                worktree_id: worktree.read(cx).id(),
                path: relative,
            });
        }
        None
    }

    fn buffer(&self, abs_path: &std::path::Path, cx: &App) -> Option<text::BufferSnapshot> {
        let path = self.project_path(abs_path, cx)?;
        let projects = self.projects.borrow().clone();
        for project in projects {
            let Some(project) = project.upgrade() else {
                continue;
            };
            let Some(buffer) = project.read(cx).buffer_store().read(cx).get_by_path(&path) else {
                continue;
            };
            return Some(buffer.read(cx).text_snapshot());
        }
        None
    }
}

#[cfg(test)]
fn clear_latency_samples() {
    if let Some(state) = review_state() {
        let mut state = state.borrow_mut();
        state.samples.clear();
        state.pending_latency.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_changes::{
        AgentHunk, BaselineSource, HunkFilter, HunkId, HunkStatus, SessionKey, agent_changes,
    };
    use agent_spi::{AgentMode, CancellationToken};
    use anyhow::Context as _;
    use editor_hunks::decide_one;
    use gpui::TestAppContext;
    use plugin_agent_fake::{FakeHarness, Script, Step};
    use project::WorktreeId;
    use std::path::PathBuf;
    use util_macros::perf;

    fn session() -> SessionKey {
        SessionKey {
            session_id: "g23".into(),
            provider: "test".into(),
            label: "G23".into(),
        }
    }

    fn hunk(id: u64, session: &SessionKey, path: ProjectPath) -> AgentHunk {
        AgentHunk {
            id: HunkId(id),
            session: session.clone(),
            path,
            status: HunkStatus::Pending,
            baseline_range: text::Point::zero()..text::Point::zero(),
            current_range: text::Anchor::min_max_range_for_buffer(
                text::BufferId::new(id).expect("buffer id"),
            ),
            additions: 1,
            deletions: 0,
            baseline_source: BaselineSource::PreWrite,
            partial: false,
        }
    }

    fn p95(samples: &[Duration]) -> Duration {
        let mut sorted = samples.to_vec();
        sorted.sort();
        let index = ((sorted.len() as f64) * 0.95).ceil() as usize - 1;
        sorted[index]
    }

    #[gpui::test]
    fn agent_label_survives_an_older_write_timer(cx: &mut TestAppContext) {
        let path = ProjectPath::root_path(WorktreeId::from_usize(7));
        let tracker = cx.update(|cx| {
            init(cx).expect("start review");
            agent_changes(cx).expect("tracker")
        });
        let state = review_state().expect("review state");
        let start = Instant::now();
        for row in 0..2 {
            tracker.update(cx, |_, cx| {
                cx.emit(AgentWriteLocation {
                    path: path.clone(),
                    session: session(),
                    row,
                    at: start + Duration::from_millis(u64::from(row)),
                });
            });
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            assert_eq!(
                state
                    .borrow()
                    .cursor_writes
                    .get(&path)
                    .map(|write| write.row),
                Some(row)
            );
        }
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert!(!state.borrow().cursor_writes.contains_key(&path));
    }

    #[gpui::test]
    fn review_plugin_is_reversible(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let kernel = moon_kernel::init(cx);
            kernel
                .register(ReviewPlugin)
                .expect("register review plugin");
            let path = ProjectPath::root_path(WorktreeId::from_usize(7));
            moon_kernel::verify_plugin_reversibility(
                &kernel,
                &REVIEW_PLUGIN_ID,
                |_registry, cx| {
                    let backend = review_state()
                        .and_then(|state| state.borrow().test_backend.clone())
                        .context("in-memory tracker")?;
                    backend.insert_hunk(
                        PathBuf::from("/tmp/g23.txt"),
                        hunk(1, &session(), path.clone()),
                        "before".into(),
                        "after".into(),
                        "after".into(),
                    )?;
                    let markers = workspace_spi::file_markers(&path, cx);
                    anyhow::ensure!(
                        markers.iter().any(|marker| matches!(
                            marker,
                            workspace_spi::FileMarker::AgentUnreviewed { count: 1, .. }
                        )),
                        "expected an unreviewed marker, got {markers:?}"
                    );
                    anyhow::ensure!(
                        workspace_spi::commit_guards(std::slice::from_ref(&path), cx).is_some(),
                        "expected pending agent changes to block commits"
                    );
                    anyhow::ensure!(
                        matches!(
                            workspace_spi::format_guards(&path, cx),
                            workspace_spi::FormatDecision::Skip { .. }
                        ),
                        "expected pending agent changes to skip formatting"
                    );
                    let unrelated_path = ProjectPath::root_path(WorktreeId::from_usize(8));
                    anyhow::ensure!(
                        workspace_spi::commit_guards(std::slice::from_ref(&unrelated_path), cx)
                            .is_none(),
                        "unrelated paths must not block commits"
                    );
                    Ok(())
                },
                cx,
            )
            .expect("review plugin reverses");
            assert!(review_state().is_none());
            assert!(workspace_spi::file_markers(&path, cx).is_empty());
            assert!(workspace_spi::commit_guards(std::slice::from_ref(&path), cx).is_none());
            assert!(matches!(
                workspace_spi::format_guards(&path, cx),
                workspace_spi::FormatDecision::Allow
            ));
        });
    }

    #[test]
    fn a_later_write_does_not_restart_glow_on_an_old_hunk() {
        let session = session();
        let path = ProjectPath::root_path(WorktreeId::from_usize(1));
        let first = hunk(1, &session, path.clone());
        let second = hunk(2, &session, path);
        let mut state = ReviewState::default();
        let first_write = Instant::now();
        note_new_hunks(&mut state, std::slice::from_ref(&first), first_write);
        let second_write = first_write + Duration::from_millis(50);
        note_new_hunks(&mut state, &[first.clone(), second.clone()], second_write);
        assert_eq!(state.glow_started.get(&first.id), Some(&first_write));
        assert_eq!(state.glow_started.get(&second.id), Some(&second_write));

        let mut seeded = ReviewState::default();
        seeded.known_hunks.insert(first.id);
        note_new_hunks(&mut seeded, &[first.clone(), second.clone()], second_write);
        assert!(!seeded.glow_started.contains_key(&first.id));
        assert_eq!(seeded.glow_started.get(&second.id), Some(&second_write));
    }

    #[perf(iterations = 1)]
    #[gpui::test]
    async fn hunk_latency_p95_stays_within_200ms(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            assets::Assets.load_test_fonts(cx);
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            init(cx).expect("start review");
        });
        let mut next_id = 1u64;
        for count in [1usize, 10, 100] {
            let directory = tempfile::tempdir().expect("temp directory");
            let script = Script {
                steps: (0..count)
                    .map(|index| Step::Write {
                        path: PathBuf::from(format!("file{index}.txt")),
                        contents: format!("agent {index}\n"),
                    })
                    .collect(),
            };
            FakeHarness::from_script(script)
                .execute(
                    directory.path(),
                    None,
                    AgentMode::Edit,
                    CancellationToken::new(),
                )
                .await
                .expect("fake agent writes");

            let mut windows = Vec::new();
            for index in 0..count {
                let name = format!("file{index}.txt");
                let absolute = directory.path().join(&name);
                let contents = std::fs::read_to_string(&absolute).expect("read agent file");
                let window = cx.add_window(|window, cx| {
                    let buffer = cx.new(|cx| language::Buffer::local(contents.clone(), cx));
                    Editor::for_buffer(buffer, None, window, cx)
                });
                windows.push((window, absolute, contents));
            }

            {
                clear_latency_samples();
                let backend = review_state()
                    .and_then(|state| state.borrow().test_backend.clone())
                    .expect("in-memory tracker");
                let tracker = cx.update(|cx| agent_changes(cx).expect("tracker"));
                let session = session();
                for (window, absolute, contents) in &windows {
                    let id = next_id;
                    next_id += 1;
                    window
                        .update(cx, |editor, _window, cx| {
                            let buffer = editor.active_buffer(cx).expect("buffer");
                            let snapshot = buffer.read(cx).text_snapshot();
                            let path = editor_hunks::project_path_of(&buffer, cx).expect("path");
                            let mut agent_hunk = hunk(id, &session, path);
                            agent_hunk.current_range =
                                snapshot.anchor_before(0)..snapshot.anchor_after(snapshot.len());
                            backend
                                .insert_hunk(
                                    absolute.clone(),
                                    agent_hunk,
                                    "before".into(),
                                    contents.clone(),
                                    contents.clone(),
                                )
                                .expect("insert hunk");
                            tracker.update(cx, |tracker, cx| {
                                tracker.record_agent_write(&session, absolute, None, cx);
                            });
                            cx.notify();
                        })
                        .expect("record write");
                    cx.update_window((*window).into(), |_, window, cx| {
                        window.draw(cx).clear(cx);
                        window.remove_window();
                    })
                    .expect("draw");
                }
                let samples = review_state()
                    .map(|state| state.borrow().samples.clone())
                    .unwrap_or_default();
                assert_eq!(
                    samples.len(),
                    count,
                    "{count} hunks should each record a sample"
                );
                let percentile = p95(&samples);
                assert!(
                    percentile <= Duration::from_millis(200),
                    "p95 for {count} hunks was {percentile:?}"
                );
            }
        }
    }

    #[gpui::test]
    fn conflict_requires_an_explicit_choice(cx: &mut TestAppContext) {
        use agent_changes::{ConflictSource, Resolution};
        cx.update(|cx| {
            init(cx).expect("start review");
            let backend = review_state()
                .and_then(|state| state.borrow().test_backend.clone())
                .expect("backend");
            let session = session();
            for (number, resolution, expected) in [
                (1, Resolution::KeepMine, "mine"),
                (2, Resolution::TakeAgent, "agent"),
            ] {
                let mut change = hunk(
                    number,
                    &session,
                    ProjectPath::root_path(WorktreeId::from_usize(3)),
                );
                change.status = HunkStatus::Conflicted {
                    by: ConflictSource::Human,
                };
                let id = change.id;
                backend
                    .insert_hunk(
                        PathBuf::from("/tmp/conflict"),
                        change.clone(),
                        "before".into(),
                        "agent".into(),
                        "mine".into(),
                    )
                    .expect("insert");
                for accept in [true, false] {
                    decide_one(&session, id, &change.status, accept, cx);
                    decide_all(std::slice::from_ref(&change), accept, cx);
                    assert_eq!(backend.current(id).as_deref(), Some("mine"));
                }
                editor_hunks::resolve_conflict(&session, id, resolution, cx);
                assert_eq!(backend.current(id).as_deref(), Some(expected));
            }
        });
    }
    #[gpui::test]
    fn undo_reject_restores_pending_text(cx: &mut TestAppContext) {
        let id = HunkId(41);
        let backend = cx.update(|cx| {
            init(cx).expect("start review");
            let backend = review_state()
                .and_then(|state| state.borrow().test_backend.clone())
                .expect("backend");
            let path = ProjectPath::root_path(WorktreeId::from_usize(3));
            backend
                .insert_hunk(
                    PathBuf::from("/tmp/undo.txt"),
                    hunk(id.0, &session(), path),
                    "before".into(),
                    "after".into(),
                    "after".into(),
                )
                .expect("insert");
            decide_one(&session(), id, &HunkStatus::Pending, false, cx);
            backend
        });
        cx.executor().run_until_parked();
        assert_eq!(backend.current(id).as_deref(), Some("before"));
        cx.update(|cx| cx.dispatch_action(&UndoDecision));
        cx.executor().run_until_parked();
        assert_eq!(backend.current(id).as_deref(), Some("after"));
        cx.update(|cx| {
            let tracker = agent_changes(cx).expect("tracker");
            assert!(
                tracker
                    .read(cx)
                    .hunks(HunkFilter::Project, cx)
                    .iter()
                    .any(|change| change.id == id && matches!(change.status, HunkStatus::Pending))
            );
        });
    }

    #[gpui::test]
    fn undo_is_offered_for_five_seconds_after_a_reject(cx: &mut TestAppContext) {
        let id = HunkId(42);
        cx.update(|cx| {
            init(cx).expect("start review");
            let backend = review_state()
                .and_then(|state| state.borrow().test_backend.clone())
                .expect("backend");
            let path = ProjectPath::root_path(WorktreeId::from_usize(3));
            backend
                .insert_hunk(
                    PathBuf::from("/tmp/undo-window.txt"),
                    hunk(id.0, &session(), path),
                    "before".into(),
                    "after".into(),
                    "after".into(),
                )
                .expect("insert");
            decide_one(&session(), id, &HunkStatus::Pending, false, cx);
        });
        cx.executor().run_until_parked();
        let state = review_state().expect("review state");
        assert!(state.borrow().last_reject.is_some());
        cx.executor()
            .advance_clock(Duration::from_secs(5) - Duration::from_millis(100));
        cx.run_until_parked();
        assert!(state.borrow().last_reject.is_some());
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(state.borrow().last_reject.is_none());
        assert_eq!(review_scene::UNDO_WINDOW, Duration::from_secs(5));
    }

    #[gpui::test]
    fn accepting_a_hunk_records_the_decision(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(cx).expect("start review");
            let backend = review_state()
                .and_then(|state| state.borrow().test_backend.clone())
                .expect("backend");
            let path = ProjectPath::root_path(WorktreeId::from_usize(3));
            let session = session();
            backend
                .insert_hunk(
                    PathBuf::from("/tmp/decide.txt"),
                    hunk(40, &session, path.clone()),
                    "before".into(),
                    "after".into(),
                    "after".into(),
                )
                .expect("insert");
            decide_one(&session, HunkId(40), &HunkStatus::Pending, true, cx);
            let tracker = agent_changes(cx).expect("tracker");
            let hunks = tracker.read(cx).hunks(HunkFilter::Path(path), cx);
            assert!(
                hunks
                    .iter()
                    .any(|hunk| matches!(hunk.status, HunkStatus::Accepted))
            );
        });
    }

    #[gpui::test]
    async fn typing_while_a_file_is_saved_does_not_hide_the_save(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            init(cx).expect("start review");
        });
        let backend = review_state()
            .and_then(|state| state.borrow().test_backend.clone())
            .expect("backend");
        let files = project::FakeFs::new(cx.executor());
        files
            .insert_tree("/project", serde_json::json!({"a.txt": "one\n"}))
            .await;
        let project = project::Project::test(files, ["/project".as_ref()], cx).await;
        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer("/project/a.txt", cx)
            })
            .await
            .expect("buffer");
        let edit = |text: &'static str, source: BufferEditSource, cx: &mut TestAppContext| {
            buffer.update(cx, |buffer, cx| {
                buffer.start_transaction();
                buffer.edit([(0..0, text)], None, cx);
                buffer.end_transaction_with_source(source, cx);
            });
        };
        let save = |cx: &mut TestAppContext| {
            project.update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        };
        let path = PathBuf::from("/project/a.txt");
        let noted = |text: &str| (path.clone(), text.to_string());

        edit("a", BufferEditSource::User, cx);
        let saving = save(cx);
        edit("b", BufferEditSource::User, cx);
        saving.await.expect("save");
        cx.run_until_parked();
        assert_eq!(backend.person_saves(), [noted("aone\n")]);
        save(cx).await.expect("save");
        cx.run_until_parked();
        assert_eq!(backend.person_saves(), [noted("aone\n"), noted("baone\n")]);

        // The agent's own save is not the person's, even when they type while it runs.
        edit("X", BufferEditSource::Agent, cx);
        let saving = save(cx);
        edit("c", BufferEditSource::User, cx);
        saving.await.expect("save");
        cx.run_until_parked();
        assert_eq!(backend.person_saves().len(), 2);
        save(cx).await.expect("save");
        cx.run_until_parked();
        assert_eq!(backend.person_saves()[2..], [noted("cXbaone\n")]);

        // A save the ledger could not be told of is still owed to it.
        let large = "x".repeat(PERSON_EDIT_LIMIT_BYTES + 1);
        buffer.update(cx, |buffer, cx| {
            buffer.start_transaction();
            buffer.edit([(0..0, large.as_str())], None, cx);
            buffer.end_transaction_with_source(BufferEditSource::User, cx);
        });
        save(cx).await.expect("save");
        cx.run_until_parked();
        assert_eq!(backend.person_saves().len(), 3);
        buffer.update(cx, |buffer, cx| {
            buffer.start_transaction();
            buffer.edit([(0..large.len(), "")], None, cx);
            buffer.end_transaction_with_source(BufferEditSource::Agent, cx);
        });
        save(cx).await.expect("save");
        cx.run_until_parked();
        assert_eq!(backend.person_saves()[3..], [noted("cXbaone\n")]);
    }

    #[gpui::test]
    async fn only_a_person_s_saves_are_noted(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            init(cx).expect("start review");
        });
        let backend = review_state()
            .and_then(|state| state.borrow().test_backend.clone())
            .expect("backend");
        let files = project::FakeFs::new(cx.executor());
        files
            .insert_tree("/project", serde_json::json!({"a.txt": "one\r\ntwo\r\n"}))
            .await;
        let project = project::Project::test(files, ["/project".as_ref()], cx).await;
        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer("/project/a.txt", cx)
            })
            .await
            .expect("buffer");
        for source in [BufferEditSource::Agent, BufferEditSource::User] {
            buffer.update(cx, |buffer, cx| {
                buffer.start_transaction();
                buffer.edit([(0..0, "x")], None, cx);
                buffer.end_transaction_with_source(source, cx);
            });
            project
                .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
                .await
                .expect("save");
            cx.run_until_parked();
            let expected = match source {
                BufferEditSource::User => {
                    vec![(PathBuf::from("/project/a.txt"), "xxone\r\ntwo\r\n".into())]
                }
                _ => Vec::new(),
            };
            assert_eq!(backend.person_saves(), expected, "{source:?}");
        }
    }
}
