mod editor_hunks;
mod markers;

use std::{
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use agent_changes::{
    AGENT_CHANGES_SERVICE, AgentChangeTracker, ChangeEvent, HunkId, HunkStatus, SessionKey,
    agent_changes,
};
use anyhow::Result;
use editor::hunk_source::accept_fade;
use editor::Editor;
use editor_hunks::{
    decide_all, decide_one, hunk_at_cursor, install_editor, pending_in_active_buffer,
    select_adjacent, with_focused_editor,
};
use gpui::{App, AppContext as _, Entity, Subscription, WeakEntity};
use moon_actions::agent_review::{AcceptAll, AcceptHunk, NextHunk, PrevHunk, RejectAll, RejectHunk};
use moon_kernel::{KernelError, Plugin, PluginContext, PluginId, PluginManifest};
use project::ProjectPath;
use text::Anchor;

use crate::markers::marker_for;

pub const HUNK_LATENCY_SPAN: &str = "agent.hunk_latency";
const REVIEW_PLUGIN_ID: PluginId = PluginId::new_static("moon.agent.review");

#[derive(Clone)]
pub(crate) struct ShownHunk {
    pub id: HunkId,
    pub session: SessionKey,
    pub range: Range<Anchor>,
    pub buffer_id: text::BufferId,
    pub status: HunkStatus,
}

#[derive(Clone, Copy)]
pub(crate) struct Fade {
    pub started: Instant,
    pub duration: Duration,
}

#[derive(Default)]
pub(crate) struct ReviewState {
    pub(crate) glow_until: HashMap<ProjectPath, Instant>,
    pub(crate) fades: HashMap<HunkId, Fade>,
    pub(crate) shown: Vec<ShownHunk>,
    pending_latency: HashMap<ProjectPath, Instant>,
    editors: Vec<WeakEntity<Editor>>,
    installs: Vec<Subscription>,
    #[cfg(test)]
    samples: Vec<Duration>,
    #[cfg(test)]
    test_backend: Option<Rc<agent_changes::in_memory::InMemoryBackend>>,
}

thread_local! {
    static REVIEW: RefCell<Option<Rc<RefCell<ReviewState>>>> = const { RefCell::new(None) };
}

pub(crate) fn review_state() -> Option<Rc<RefCell<ReviewState>>> {
    REVIEW.with(|slot| slot.borrow().clone())
}

fn set_review(state: Option<Rc<RefCell<ReviewState>>>) {
    REVIEW.with(|slot| *slot.borrow_mut() = state);
}

pub(crate) fn schedule_editor_notify(cx: &mut App) {
    cx.defer(|cx| {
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
        PluginManifest::new(REVIEW_PLUGIN_ID, "Agent Review".into()).provides_foreground(
            &AGENT_CHANGES_SERVICE,
        )
    }

    fn activate(&self, context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
        let state = Rc::new(RefCell::new(ReviewState::default()));
        set_review(Some(state.clone()));
        let retained = state.clone();
        context.effects().effect(move |_| {
            retained.borrow_mut().installs.clear();
            retained.borrow_mut().editors.clear();
            set_review(None);
        });

        #[cfg(not(test))]
        {
            let projects = observe_projects(cx);
            context.effects().retain_subscription(projects);
        }
        let tracker = open_tracker(&state, cx)?;
        let events = cx.subscribe(&tracker, |_tracker, event, cx| match event {
            ChangeEvent::WriteObserved { path, at, .. } => {
                let until = Instant::now() + accept_fade(cx.reduce_motion());
                if let Some(state) = review_state() {
                    let mut state = state.borrow_mut();
                    state.pending_latency.insert(path.clone(), *at);
                    state.glow_until.insert(path.clone(), until);
                }
                schedule_editor_notify(cx);
            }
            ChangeEvent::HunksChanged { paths } => {
                workspace_spi::notify_file_markers_changed(paths.clone(), cx);
                schedule_editor_notify(cx);
            }
            ChangeEvent::DecisionApplied { .. }
            | ChangeEvent::SessionSummary { .. }
            | ChangeEvent::SaveFailed { .. }
            | ChangeEvent::KeptFileNeedsAttention { .. } => {}
        });
        context.effects().retain_subscription(events);
        context.provide_foreground(&AGENT_CHANGES_SERVICE, tracker)?;

        workspace_spi::register_file_marker_provider(
            context.effects(),
            cx,
            |path, cx| {
                let tracker = agent_changes(cx)?;
                let hunks = tracker
                    .read(cx)
                    .hunks(agent_changes::HunkFilter::Path(path.clone()), cx);
                marker_for(&hunks)
            },
        );

        let editors = cx.observe_new::<Editor>(|editor, _, cx| install_editor(editor, cx));
        context.effects().retain_subscription(editors);
        install_actions(cx);
        Ok(())
    }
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

fn install_actions(cx: &mut App) {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    cx.on_action(|_: &AcceptHunk, cx| act_one(true, cx));
    cx.on_action(|_: &RejectHunk, cx| act_one(false, cx));
    cx.on_action(|_: &AcceptAll, cx| act_all(true, cx));
    cx.on_action(|_: &RejectAll, cx| act_all(false, cx));
    cx.on_action(|_: &NextHunk, cx| act_move(true, cx));
    cx.on_action(|_: &PrevHunk, cx| act_move(false, cx));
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
    with_focused_editor(cx, |editor, _window, cx| {
        let hunks = editor.update(cx, |editor, cx| pending_in_active_buffer(editor, cx));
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
    let backend = DiskBackend::new(ledger, restored, resolver, cx)?;
    Ok(cx.new(|_| AgentChangeTracker::new(Rc::new(backend))))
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
fn flush_presented_latency() {
    let Some(state) = review_state() else {
        return;
    };
    let mut state = state.borrow_mut();
    let pending = std::mem::take(&mut state.pending_latency);
    for (_path, at) in pending {
        let duration = at.elapsed();
        state.samples.push(duration);
        moon_metrics::record_latency(HUNK_LATENCY_SPAN, duration, &[]);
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
                        markers
                            .iter()
                            .any(|marker| matches!(marker, workspace_spi::FileMarker::AgentUnreviewed { count: 1 })),
                        "expected an unreviewed marker, got {markers:?}"
                    );
                    Ok(())
                },
                cx,
            )
            .expect("review plugin reverses");
            assert!(review_state().is_none());
            assert!(workspace_spi::file_markers(&path, cx).is_empty());
        });
    }

    #[perf(iterations = 1)]
    #[gpui::test]
    async fn hunk_latency_p95_stays_within_200ms(cx: &mut TestAppContext) {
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

            cx.update(|cx| {
                init(cx).expect("start review");
                clear_latency_samples();
                let backend = review_state()
                    .and_then(|state| state.borrow().test_backend.clone())
                    .expect("in-memory tracker");
                let tracker = agent_changes(cx).expect("tracker");
                let session = session();
                for index in 0..count {
                    let absolute = directory.path().join(format!("file{index}.txt"));
                    let id = next_id;
                    next_id += 1;
                    backend
                        .insert_hunk(
                            absolute.clone(),
                            hunk(
                                id,
                                &session,
                                ProjectPath::root_path(WorktreeId::from_usize(id as usize)),
                            ),
                            "before".into(),
                            "after".into(),
                            "after".into(),
                        )
                        .expect("insert hunk");
                    tracker.update(cx, |tracker, cx| {
                        tracker.record_agent_write(&session, &absolute, None, cx);
                    });
                }
            });
            cx.update(|_cx| {
                flush_presented_latency();
                let samples = review_state()
                    .map(|state| state.borrow().samples.clone())
                    .unwrap_or_default();
                assert_eq!(samples.len(), count, "{count} hunks should each record a sample");
                let percentile = p95(&samples);
                assert!(
                    percentile <= Duration::from_millis(200),
                    "p95 for {count} hunks was {percentile:?}"
                );
            });
        }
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
            assert!(hunks.iter().any(|hunk| matches!(hunk.status, HunkStatus::Accepted)));
        });
    }
}
