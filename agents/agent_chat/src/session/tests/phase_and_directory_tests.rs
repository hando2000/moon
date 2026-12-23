use std::{
    cell::RefCell,
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_changes::{
    AGENT_CHANGES_SERVICE, AgentChangeTracker, AgentHunk, BaselineSource, HunkId, HunkStatus,
    SessionKey, in_memory::InMemoryBackend,
};
use agent_harness::{
    AgentEvent, AgentProfileId, DoneStatus, Harness, HarnessDescriptor, HarnessError, Model,
    ReasoningLevel, RunControls, RunRequest, SteeringMode, ToolCall, UserInputQuestion,
};
use agent_spi::{
    ContextChip, FakeProviderStatus, PROVIDER_STATUS_SERVICE, ProviderAvailability,
    SessionDirectoryEvent, SessionPhase, SessionTarget, StartRefused, TurnOrigin, TurnRequest,
    contract_tests,
};
use async_trait::async_trait;
use futures::{StreamExt as _, stream::BoxStream};
use gpui::{
    App, AppContext as _, Entity, SharedString, TestAppContext, UpdateGlobal as _,
    VisualContext as _,
};
use moon_kernel::{EffectScope, Plugin, PluginContext, PluginId, PluginManifest};
use plugin_agent_fake::{FakeHarness, Script, Step};
use project::trusted_worktrees::{self, PathTrust, TrustedWorktrees};
use settings::SettingsStore;
use workspace::AgentActivity;

use super::{AgentStore, new_store, run_until, session_id, update_chat_settings};
use crate::{
    agent_chat_settings::{AgentChatSettingsContent, SessionLimitBehavior},
    session::session_directory_for_store,
};

const FAKE_PROFILE_ID: AgentProfileId = AgentProfileId::new_static("fake");

enum FakeTurn {
    Script(Script),
    FailStart(HarnessError),
    Gated {
        initial: Script,
        release: tokio::sync::oneshot::Receiver<Script>,
    },
    AskAndFinish {
        question: UserInputQuestion,
    },
}

#[derive(Clone, Default)]
struct ScriptedFakeHarness {
    turns: Arc<Mutex<VecDeque<FakeTurn>>>,
    requests: Arc<Mutex<Vec<RunRequest>>>,
    modes: Arc<Mutex<Vec<agent_spi::AgentMode>>>,
}

impl ScriptedFakeHarness {
    fn new(turns: impl IntoIterator<Item = FakeTurn>) -> Self {
        Self {
            turns: Arc::new(Mutex::new(turns.into_iter().collect())),
            requests: Arc::new(Mutex::new(Vec::new())),
            modes: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn push(&self, turn: FakeTurn) {
        self.turns.lock().expect("lock fake turns").push_back(turn);
    }

    fn requests(&self) -> Vec<RunRequest> {
        self.requests.lock().expect("lock fake requests").clone()
    }

    fn recorded_modes(&self) -> Vec<agent_spi::AgentMode> {
        self.modes.lock().expect("lock fake modes").clone()
    }
}

#[async_trait]
impl Harness for ScriptedFakeHarness {
    fn id(&self) -> AgentProfileId {
        FAKE_PROFILE_ID
    }

    fn display_name(&self) -> &str {
        "Fake"
    }

    fn supports_steering(&self) -> bool {
        false
    }

    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }

    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[]
    }

    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(Vec::new())
    }

    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        self.modes
            .lock()
            .expect("lock fake modes")
            .push(*controls.mode.borrow());
        if !controls.trusted {
            return Err(HarnessError::Protocol("workspace is not trusted".into()));
        }
        self.requests
            .lock()
            .expect("lock fake requests")
            .push(request.clone());
        let turn = self
            .turns
            .lock()
            .expect("lock fake turns")
            .pop_front()
            .unwrap_or_else(|| {
                FakeTurn::Script(Script {
                    steps: vec![
                        Step::Emit(session_started_event("fake-default")),
                        Step::Emit(done_event(DoneStatus::Completed, None)),
                    ],
                })
            });

        match turn {
            FakeTurn::Script(script) => {
                FakeHarness::from_script(script)
                    .run(request, controls)
                    .await
            }
            FakeTurn::FailStart(error) => Err(error),
            FakeTurn::Gated { initial, release } => {
                let cwd = PathBuf::from(request.cwd.clone());
                let gate = controls.permission_gate.clone();
                let mode = *controls.mode.borrow();
                let cancel = controls.interrupt.clone();
                let initial_stream = FakeHarness::from_script(initial)
                    .run(
                        request.clone(),
                        RunControls {
                            request_input: controls.request_input,
                            steering: controls.steering,
                            interrupt: cancel.clone(),
                            permission: controls.permission,
                            mode: controls.mode,
                            permission_gate: gate.clone(),
                            session_id: controls.session_id,
                            trusted: controls.trusted,
                        },
                    )
                    .await?;
                let tail = futures::stream::once(async move {
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            futures::stream::iter(Vec::new()).boxed()
                        }
                        released = release => {
                            match released {
                                Ok(script) => {
                                    let (_, steering) = tokio::sync::mpsc::channel(1);
                                    let (_, permission) = tokio::sync::watch::channel(agent_harness::PermissionMode::Auto);
                                    let tail_controls = RunControls {
                                        request_input: Box::new(|_| {
                                            let (_tx, rx) = tokio::sync::oneshot::channel();
                                            rx
                                        }),
                                        steering,
                                        interrupt: cancel,
                                        permission,
                                        mode: agent_spi::fixed_agent_mode(mode),
                                        permission_gate: gate,
                                        session_id: SharedString::default(),
                                        trusted: true,
                                    };
                                    let mut tail_request = request;
                                    tail_request.cwd = cwd.to_string_lossy().into_owned();
                                    FakeHarness::from_script(script)
                                        .run(tail_request, tail_controls)
                                        .await
                                        .unwrap_or_else(|error| {
                                            futures::stream::iter(vec![Err(error)]).boxed()
                                        })
                                }
                                Err(_) => futures::stream::iter(Vec::new()).boxed(),
                            }
                        }
                    }
                })
                .flatten();
                Ok(initial_stream.chain(tail).boxed())
            }
            FakeTurn::AskAndFinish { question } => {
                let request_input = controls.request_input;
                let cancel = controls.interrupt;
                let started = futures::stream::iter(vec![Ok(session_started_event("fake-ask"))]);
                let follow_up = futures::stream::once(async move {
                    let answer_rx = request_input(vec![question]);
                    let answered = tokio::select! {
                        _ = cancel.cancelled() => false,
                        result = answer_rx => result.is_ok(),
                    };
                    let mut events = Vec::new();
                    if answered {
                        events.push(Ok(AgentEvent::TextDelta {
                            text: "answered".into(),
                        }));
                        events.push(Ok(done_event(DoneStatus::Completed, None)));
                    }
                    futures::stream::iter(events)
                })
                .flatten();
                Ok(started.chain(follow_up).boxed())
            }
        }
    }
}

fn session_started_event(session_id: &str) -> AgentEvent {
    AgentEvent::SessionStarted {
        harness: FAKE_PROFILE_ID,
        model: "fake-1".into(),
        tools: Vec::new(),
        cwd: String::new(),
        session_id: session_id.into(),
        assistant_message_id: String::new(),
    }
}

fn done_event(status: DoneStatus, error: Option<&str>) -> AgentEvent {
    AgentEvent::Done {
        status,
        result: None,
        error: error.map(ToOwned::to_owned),
        session_id: None,
    }
}

fn register_fake_provider(harness: ScriptedFakeHarness, scope: &mut EffectScope, cx: &mut App) {
    let registry = agent_spi::ensure_agent_registry(cx);
    let descriptor =
        HarnessDescriptor::new(FAKE_PROFILE_ID, "Fake", move || Arc::new(harness.clone()))
            .with_priority(1);
    agent_spi::register_agent_profile_in(&registry, scope, cx, descriptor);
}

#[gpui::test]
async fn allowing_an_edit_waits_for_the_change_tracker_baseline(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("tracked.rs");
    std::fs::write(&path, "before").expect("write baseline file");
    let path = path.canonicalize().expect("canonicalize baseline file");
    let store = new_store(directory.path(), cx);
    let fake = ScriptedFakeHarness::new([]);
    let mut scope = EffectScope::default();
    cx.update(|cx| register_fake_provider(fake.clone(), &mut scope, cx));
    let session = store.update(cx, |store, cx| {
        store.create_session(FAKE_PROFILE_ID, directory.path().to_path_buf(), cx)
    });
    let session_key = session.read_with(cx, |session, _| SessionKey {
        session_id: session.metadata().id.clone().into(),
        provider: FAKE_PROFILE_ID,
        label: crate::session::title_from("edit tracked file").into(),
    });
    struct ApprovalChangesPlugin {
        session: SessionKey,
        path: PathBuf,
    }
    impl Plugin for ApprovalChangesPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest::new(
                PluginId::new_static("test.approval_changes"),
                SharedString::new_static("Approval Changes"),
            )
            .provides_foreground(&AGENT_CHANGES_SERVICE)
        }

        fn activate(
            &self,
            plugin_context: &mut PluginContext<'_>,
            cx: &mut App,
        ) -> anyhow::Result<()> {
            let backend = Rc::new(InMemoryBackend::default());
            backend.insert_hunk(
                self.path.clone(),
                AgentHunk {
                    id: HunkId(1),
                    session: self.session.clone(),
                    path: project::ProjectPath {
                        worktree_id: project::WorktreeId::from_usize(1),
                        path: util::rel_path::rel_path("tracked.rs").into(),
                    },
                    status: HunkStatus::Pending,
                    baseline_range: language::Point::zero()..language::Point::zero(),
                    current_range: language::Anchor::min_max_range_for_buffer(
                        language::BufferId::new(1).expect("buffer id"),
                    ),
                    additions: 1,
                    deletions: 0,
                    baseline_source: BaselineSource::PreWrite,
                    partial: false,
                },
                "before".into(),
                "before".into(),
                "before".into(),
            )?;
            let tracker = cx.new(|_| AgentChangeTracker::new(backend));
            plugin_context.provide_foreground(&AGENT_CHANGES_SERVICE, tracker)?;
            Ok(())
        }
    }

    cx.update(|cx| {
        let kernel = moon_kernel::init(cx);
        kernel
            .register(ApprovalChangesPlugin {
                session: session_key.clone(),
                path: path.clone(),
            })
            .expect("register approval changes tracker");
        kernel
            .activate_plugin(&PluginId::new_static("test.approval_changes"), cx)
            .expect("activate approval changes tracker");
    });
    fake.push(FakeTurn::Script(Script {
        steps: vec![
            Step::Permission(agent_spi::PermissionRequest::new(
                "edit-1",
                session_key.session_id.to_string(),
                FAKE_PROFILE_ID,
                agent_spi::PermissionKind::Edit {
                    paths: vec![PathBuf::from("tracked.rs")],
                },
                directory.path().to_path_buf(),
            )),
            Step::Emit(AgentEvent::TextDelta {
                text: "baseline captured".into(),
            }),
            Step::Emit(done_event(DoneStatus::Completed, None)),
        ],
    }));

    session.update(cx, |session, cx| {
        session.send_message("edit tracked file", cx)
    });
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| !session.approvals.is_empty())
    });
    let approval_id = session.read_with(cx, |session, _| {
        session.approvals.first().expect("edit approval").id.clone()
    });
    session.update(cx, |session, cx| {
        session.respond(&approval_id, true, false, cx)
    });
    run_until(cx, |cx| {
        super::last_reply(&session, cx).contains("baseline captured")
    });
}

#[gpui::test]
async fn approval_queue_latency_sample_reports_p95(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    let fake = ScriptedFakeHarness::new([]);
    let mut scope = EffectScope::default();
    cx.update(|cx| register_fake_provider(fake.clone(), &mut scope, cx));
    let session = store.update(cx, |store, cx| {
        store.create_session(FAKE_PROFILE_ID, directory.path().to_path_buf(), cx)
    });
    let session_id = session.read_with(cx, |session, _| session.metadata().id.clone());
    let sample_count = 40;
    let mut steps = (0..sample_count)
        .map(|index| {
            Step::Permission(
                agent_spi::PermissionRequest::new(
                    format!("network-{index}"),
                    session_id.clone(),
                    FAKE_PROFILE_ID,
                    agent_spi::PermissionKind::Network {
                        host: format!("example-{index}.test"),
                    },
                    directory.path().to_path_buf(),
                )
                .with_tool_use_id(format!("tool-{index}")),
            )
        })
        .collect::<Vec<_>>();
    steps.push(Step::Emit(done_event(DoneStatus::Completed, None)));
    fake.push(FakeTurn::Script(Script { steps }));

    session.update(cx, |session, cx| {
        session.send_message("request network approvals", cx)
    });
    let mut latencies = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.approvals.is_empty())
        });
        let (approval_id, received_at) = session.read_with(cx, |session, _| {
            let approval = session.approvals.first().expect("queued approval");
            (approval.id.clone(), approval.pending.received_at)
        });
        latencies.push(received_at.elapsed());
        session.update(cx, |session, cx| {
            session.respond(&approval_id, true, false, cx)
        });
    }
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| !session.is_working())
    });

    latencies.sort_unstable();
    let percentile_95_index = (latencies.len() * 95).div_ceil(100) - 1;
    eprintln!(
        "approval request to session-visible latency: samples={sample_count}, p50={}us, p95={}us",
        latencies[latencies.len() / 2].as_micros(),
        latencies[percentile_95_index].as_micros()
    );
}

async fn project_with_worktree(
    root: &Path,
    trusted: bool,
    cx: &mut TestAppContext,
) -> (
    Entity<project::Project>,
    Entity<project::Worktree>,
    Entity<project::worktree_store::WorktreeStore>,
) {
    cx.update(|cx| trusted_worktrees::init(Default::default(), cx));
    let fs = project::FakeFs::new(cx.executor());
    fs.insert_tree(root, serde_json::json!({ "lib.rs": "fn main() {}\n" }))
        .await;
    let project = project::Project::test(fs, [root], cx).await;
    let worktrees = project.read_with(cx, |project, _| project.worktree_store());
    let worktree = worktrees.read_with(cx, |worktrees, cx| {
        worktrees
            .visible_worktrees(cx)
            .next()
            .expect("visible worktree")
    });
    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
    let store = cx.update(|cx| TrustedWorktrees::try_get_global(cx).expect("trust store"));
    store.update(cx, |store, cx| {
        if trusted {
            store.trust(
                &worktrees,
                collections::HashSet::from_iter([PathTrust::Worktree(worktree_id)]),
                cx,
            );
        } else {
            store.restrict(
                worktrees.downgrade(),
                collections::HashSet::from_iter([PathTrust::Worktree(worktree_id)]),
                cx,
            );
        }
    });
    (project, worktree, worktrees)
}

fn install_fake_provider_status(cx: &mut TestAppContext) -> Arc<FakeProviderStatus> {
    let provider_status = Arc::new(FakeProviderStatus::default());
    struct TestProviderStatusPlugin(Arc<FakeProviderStatus>);
    impl Plugin for TestProviderStatusPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest::new(
                PluginId::new_static("test.provider_status"),
                SharedString::new_static("Test Provider Status"),
            )
            .provides_shared(&PROVIDER_STATUS_SERVICE)
        }
        fn activate(
            &self,
            plugin_context: &mut PluginContext<'_>,
            _cx: &mut App,
        ) -> anyhow::Result<()> {
            plugin_context.provide_shared(&PROVIDER_STATUS_SERVICE, self.0.clone())?;
            Ok(())
        }
    }
    cx.update(|cx| {
        let kernel = moon_kernel::init(cx);
        kernel
            .register(TestProviderStatusPlugin(provider_status.clone()))
            .expect("register provider status");
        kernel
            .activate_plugin(&PluginId::new_static("test.provider_status"), cx)
            .expect("activate provider status");
    });

    provider_status
}

#[gpui::test]
async fn fake_agent_walks_happy_and_input_edges_and_emits_directory_events(
    cx: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().expect("tempdir");
    let provider_status = install_fake_provider_status(cx);
    provider_status.set(
        FAKE_PROFILE_ID,
        ProviderAvailability::Ready {
            version: Some("1.0.0".into()),
            account_masked: None,
        },
    );
    let store = new_store(directory.path(), cx);
    let (project, _, _) = project_with_worktree(directory.path(), true, cx).await;

    let fake = ScriptedFakeHarness::new([FakeTurn::AskAndFinish {
        question: UserInputQuestion {
            id: "q-1".into(),
            header: "Choice".into(),
            question: "Run test?".into(),
            options: Vec::new(),
            multi_select: false,
            prefill: None,
            multiline: false,
            accepts_typed_answer: false,
        },
    }]);
    let mut scope = EffectScope::default();
    cx.update(|cx| register_fake_provider(fake.clone(), &mut scope, cx));

    let session_dir =
        cx.update(|cx| session_directory_for_store(store.clone(), Some(project.downgrade()), cx));
    let events: Rc<RefCell<Vec<SessionDirectoryEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let _sub = cx.update(|cx| {
        let events = events.clone();
        cx.subscribe(&session_dir, move |_, event, _| {
            events.borrow_mut().push(event.clone());
        })
    });

    let window = cx.add_empty_window();
    let handle = window.update(|window, cx| {
        let dir = session_dir.read(cx).0.clone();
        dir.start_turn(
            TurnRequest::new("run tests", TurnOrigin::Orbit)
                .provider(FAKE_PROFILE_ID)
                .context(vec![ContextChip::File {
                    path: PathBuf::from("lib.rs"),
                }]),
            window,
            cx,
        )
        .expect("start turn")
    });

    assert_eq!(
        cx.read(|cx| session_dir.read(cx).0.phase(&handle, cx)),
        Some(SessionPhase::WarmingUp)
    );

    run_until(cx, |cx| {
        cx.read(|cx| session_dir.read(cx).0.phase(&handle, cx)) == Some(SessionPhase::WaitingInput)
    });

    let session = store
        .update(cx, |store, cx| store.open_session(handle.0.as_ref(), cx))
        .await
        .expect("open session");
    session.update(cx, |session, cx| {
        session.answer(
            "q-1",
            vec![agent_harness::UserInputAnswer {
                question_id: "q-1".into(),
                labels: vec!["Yes".into()],
            }],
            cx,
        )
    });

    run_until(cx, |cx| {
        cx.read(|cx| session_dir.read(cx).0.phase(&handle, cx)) == Some(SessionPhase::Ready)
    });

    let phases: Vec<SessionPhase> = events
        .borrow()
        .iter()
        .filter_map(|event| match event {
            SessionDirectoryEvent::PhaseChanged {
                session: event_session,
                phase,
            } if event_session == &handle => Some(phase.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        phases,
        vec![
            SessionPhase::WarmingUp,
            SessionPhase::Working,
            SessionPhase::WaitingInput,
            SessionPhase::Working,
            SessionPhase::Ready,
        ]
    );
    assert!(
        events
            .borrow()
            .iter()
            .any(|event| matches!(event, SessionDirectoryEvent::SessionsChanged))
    );

    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].prompt.contains("[File lib.rs]"));
    assert!(requests[0].prompt.contains("run tests"));

    cx.update(|cx| scope.dispose(cx));
}

struct TestChangesPlugin {
    path: PathBuf,
    second: bool,
    label: SharedString,
    session_id: SharedString,
    worktree_id: project::WorktreeId,
}
impl Plugin for TestChangesPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(
            PluginId::new_static("test.changes"),
            SharedString::new_static("Test Changes"),
        )
        .provides_foreground(&AGENT_CHANGES_SERVICE)
    }
    fn activate(&self, plugin_context: &mut PluginContext<'_>, cx: &mut App) -> anyhow::Result<()> {
        let backend = Rc::new(InMemoryBackend::default());
        let file_name = self
            .path
            .file_name()
            .and_then(|file_name| file_name.to_str())
            .expect("test file name");
        let hunk = AgentHunk {
            id: HunkId(1),
            session: SessionKey {
                session_id: self.session_id.clone(),
                provider: FAKE_PROFILE_ID,
                label: self.label.clone(),
            },
            path: project::ProjectPath {
                worktree_id: self.worktree_id,
                path: util::rel_path::rel_path(file_name).into(),
            },
            status: HunkStatus::Pending,
            baseline_range: language::Point::zero()..language::Point::zero(),
            current_range: language::Anchor::min_max_range_for_buffer(
                language::BufferId::new(1).expect("buffer id"),
            ),
            additions: 1,
            deletions: 0,
            baseline_source: BaselineSource::PreWrite,
            partial: false,
        };
        if self.second {
            let mut second = hunk.clone();
            second.id = HunkId(2);
            second.path.path = util::rel_path::rel_path("second.txt").into();
            backend.insert_hunk(
                self.path.with_file_name("second.txt"),
                second,
                String::new(),
                "two".into(),
                "two".into(),
            )?;
        }
        backend.insert_hunk(
            self.path.clone(),
            hunk,
            "old".into(),
            "new".into(),
            "new".into(),
        )?;
        let tracker = cx.new(|_| AgentChangeTracker::new(backend));
        plugin_context.provide_foreground(&AGENT_CHANGES_SERVICE, tracker)?;
        Ok(())
    }
}
#[gpui::test]
async fn fake_agent_crash_resume_and_start_fresh_edges(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().expect("tempdir");
    let store = new_store(directory.path(), cx);
    let (project, worktree, _) = project_with_worktree(directory.path(), true, cx).await;

    let fake = ScriptedFakeHarness::new([
        FakeTurn::Script(Script {
            steps: vec![
                Step::Emit(session_started_event("native-session-1")),
                Step::Write {
                    path: PathBuf::from("partial.txt"),
                    contents: "written before crash".into(),
                },
                Step::Emit(AgentEvent::ToolCall {
                    id: "partial-write".into(),
                    call: ToolCall::ApplyPatch {
                        path: Some("partial.txt".into()),
                    },
                }),
                Step::Emit(AgentEvent::ToolResult {
                    id: "partial-write".into(),
                    is_error: false,
                    output: None,
                    diff: None,
                }),
                Step::Write {
                    path: PathBuf::from("second.txt"),
                    contents: "two".into(),
                },
                Step::Emit(AgentEvent::ToolCall {
                    id: "second-write".into(),
                    call: ToolCall::ApplyPatch {
                        path: Some("second.txt".into()),
                    },
                }),
                Step::Emit(AgentEvent::ToolResult {
                    id: "second-write".into(),
                    is_error: false,
                    output: None,
                    diff: None,
                }),
                Step::Emit(AgentEvent::ToolCall {
                    id: "denied-edit".into(),
                    call: ToolCall::EditFile {
                        path: "partial.txt".into(),
                        old_string: None,
                        new_string: None,
                    },
                }),
                Step::Emit(AgentEvent::ToolResult {
                    id: "denied-edit".into(),
                    is_error: true,
                    output: Some("Permission denied".into()),
                    diff: None,
                }),
                Step::Crash(1),
            ],
        }),
        FakeTurn::Script(Script {
            steps: vec![
                Step::Emit(session_started_event("native-session-1")),
                Step::Emit(AgentEvent::TextDelta {
                    text: "resumed".into(),
                }),
                Step::Crash(7),
            ],
        }),
        FakeTurn::Script(Script {
            steps: vec![
                Step::Emit(session_started_event("native-session-fresh")),
                Step::Emit(AgentEvent::TextDelta {
                    text: "fresh".into(),
                }),
                Step::Emit(done_event(DoneStatus::Completed, None)),
            ],
        }),
    ]);
    let mut scope = EffectScope::default();
    cx.update(|cx| register_fake_provider(fake.clone(), &mut scope, cx));

    let session = store.update(cx, |store, cx| {
        let session = store.create_session(FAKE_PROFILE_ID, directory.path().to_path_buf(), cx);
        session.update(cx, |session, _| session.bind_native_project(&project));
        session
    });

    cx.update(|cx| {
        let kernel = moon_kernel::init(cx);
        let active = session.read(cx);
        kernel
            .register(TestChangesPlugin {
                path: directory.path().join("partial.txt"),
                session_id: active.metadata.id.clone().into(),
                label: active.display_name.clone(),
                second: true,
                worktree_id: worktree.read(cx).id(),
            })
            .expect("register tracker");
        kernel
            .activate_plugin(&PluginId::new_static("test.changes"), cx)
            .expect("activate tracker");
    });
    let tracker = cx.read(|cx| agent_changes::agent_changes(cx).expect("tracker"));
    let write_observations = Rc::new(RefCell::new(Vec::new()));
    let _write_subscription = cx.update({
        let write_observations = write_observations.clone();
        |cx| {
            cx.subscribe(&tracker, move |_, event, _| {
                if let agent_changes::ChangeEvent::WriteObserved { path, .. } = event {
                    write_observations
                        .borrow_mut()
                        .push(path.path.as_unix_str().to_owned());
                }
            })
        }
    });
    session.update(cx, |session, cx| session.send_message("do work", cx));
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| {
            matches!(session.phase(), SessionPhase::Crashed { .. })
        })
    });

    assert_eq!(
        std::fs::read_to_string(directory.path().join("partial.txt")).expect("partial file kept"),
        "written before crash"
    );
    assert_eq!(
        std::fs::read_to_string(directory.path().join("second.txt")).expect("second file kept"),
        "two"
    );
    let mut observed_writes = write_observations.borrow().clone();
    observed_writes.sort();
    assert_eq!(observed_writes, ["partial.txt", "second.txt"]);
    session.read_with(cx, |session, _| {
        match session.phase() {
            SessionPhase::Crashed {
                exit_code,
                output_tail,
                ..
            } => {
                assert_eq!(*exit_code, Some(1));
                assert!(!output_tail.is_empty());
            }
            other => panic!("expected Crashed, got {other:?}"),
        }
        assert_eq!(session.agent_activity(), Some(AgentActivity::Error));
    });

    let (session_key, mut partial_hunks) = tracker.read_with(cx, |tracker, cx| {
        let changes = tracker.hunks(agent_changes::HunkFilter::PendingOnly, cx);
        assert_eq!(changes.len(), 2);
        assert!(
            changes.iter().all(|change| change.partial),
            "both changes from the crashed turn need partial-review status"
        );
        assert!(
            changes
                .iter()
                .all(|change| matches!(change.status, HunkStatus::Pending)),
            "a crash must not make either change unreviewable"
        );
        (changes[0].session.clone(), changes)
    });
    partial_hunks.sort_by_key(|hunk| hunk.id.0);
    let first_hunk = partial_hunks[0].id;
    let second_hunk = partial_hunks[1].id;
    let first_review = cx.update(|cx| {
        tracker.update(cx, |tracker, cx| {
            let epoch = tracker.open_review_epoch(session_key.clone(), cx);
            tracker.accept(epoch, &[first_hunk], cx)
        })
    });
    assert!(first_review.is_ok(), "partial hunks remain reviewable");
    tracker.read_with(cx, |tracker, cx| {
        let reviewed = tracker.hunks(agent_changes::HunkFilter::Project, cx);
        let accepted = reviewed
            .iter()
            .find(|hunk| hunk.id == first_hunk)
            .expect("first hunk remains in the review ledger");
        assert_eq!(accepted.status, HunkStatus::Accepted);
        assert!(accepted.partial);
        let remaining = reviewed
            .iter()
            .find(|hunk| hunk.id == second_hunk)
            .expect("second hunk remains in the review ledger");
        assert_eq!(remaining.status, HunkStatus::Pending);
        assert!(remaining.partial);
    });
    assert!(session.update(cx, |session, cx| {
        session.resume_after_crash("continue work", cx)
    }));
    assert_eq!(
        session.read_with(cx, |session, _| session.phase().clone()),
        SessionPhase::WarmingUp
    );
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| {
            matches!(
                session.phase(),
                SessionPhase::Crashed {
                    exit_code: Some(7),
                    ..
                }
            )
        })
    });
    tracker.read_with(cx, |tracker, cx| {
        let hunks = tracker.hunks(agent_changes::HunkFilter::Project, cx);
        let remaining = hunks
            .iter()
            .find(|hunk| hunk.id == second_hunk)
            .expect("unreviewed partial hunk survives recovery");
        assert_eq!(remaining.status, HunkStatus::Pending);
        assert!(remaining.partial);
        assert_eq!(
            hunks
                .iter()
                .find(|hunk| hunk.id == first_hunk)
                .map(|hunk| &hunk.status),
            Some(&HunkStatus::Accepted)
        );
    });
    assert_eq!(
        fake.requests()[1].resume.as_deref(),
        Some("native-session-1"),
        "resume_after_crash keeps the native session id"
    );
    let rejected = cx.update(|cx| {
        tracker.update(cx, |tracker, cx| {
            let epoch = tracker.open_review_epoch(session_key.clone(), cx);
            tracker.reject(epoch, &[second_hunk], cx)
        })
    });
    assert!(
        rejected.await.is_ok(),
        "partial changes can still be rejected"
    );
    tracker.read_with(cx, |tracker, cx| {
        assert!(
            tracker
                .hunks(agent_changes::HunkFilter::PendingOnly, cx)
                .is_empty()
        );
    });

    assert!(session.update(cx, |session, cx| {
        session.start_fresh_with_summary("Summary: partial.txt written".into(), cx)
    }));
    assert_eq!(
        session.read_with(cx, |session, _| session.phase().clone()),
        SessionPhase::WarmingUp
    );
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| *session.phase() == SessionPhase::Ready)
    });
    assert_eq!(
        fake.requests()[2].resume,
        None,
        "start_fresh_with_summary clears the native session id"
    );
    assert_eq!(
        session.read_with(cx, |session, _| session
            .metadata()
            .native_session_id
            .clone()),
        Some("native-session-fresh".into())
    );

    cx.update(|cx| scope.dispose(cx));
}

#[gpui::test]
async fn fake_agent_rate_limit_auth_stop_and_offline_queue_edges(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().expect("tempdir");
    let store = new_store(directory.path(), cx);
    let (project, worktree, worktrees) = project_with_worktree(directory.path(), true, cx).await;
    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());

    // 1. WarmingUp -> NeedsAuth -> Ready
    let fake = ScriptedFakeHarness::new([FakeTurn::FailStart(HarnessError::Protocol(
        "401 unauthorized".into(),
    ))]);
    let mut scope = EffectScope::default();
    cx.update(|cx| register_fake_provider(fake.clone(), &mut scope, cx));

    let session = store.update(cx, |store, cx| {
        let session = store.create_session(FAKE_PROFILE_ID, directory.path().to_path_buf(), cx);
        session.update(cx, |session, _| session.bind_native_project(&project));
        session
    });
    session.update(cx, |session, cx| session.send_message("auth check", cx));
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| *session.phase() == SessionPhase::NeedsAuth)
    });
    assert_eq!(
        session.read_with(cx, |session, _| session.agent_activity()),
        Some(AgentActivity::SignIn)
    );
    session.update(cx, |session, cx| session.mark_authenticated(cx));
    assert_eq!(
        session.read_with(cx, |session, _| session.phase().clone()),
        SessionPhase::Ready
    );

    // 2. Working -> RateLimited { until } -> Ready (via GPUI timer)
    let until = chrono::Utc::now() + chrono::Duration::seconds(30);
    fake.push(FakeTurn::Script(Script {
        steps: vec![
            Step::Emit(session_started_event("rate-limited")),
            Step::Emit(done_event(
                DoneStatus::Errored,
                Some(&format!(
                    "HTTP 429 rate limit resets at {}",
                    until.to_rfc3339()
                )),
            )),
        ],
    }));
    session.update(cx, |session, cx| session.send_message("hit limit", cx));
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| {
            matches!(
                session.phase(),
                SessionPhase::RateLimited { until: Some(_) }
            )
        })
    });
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    assert_eq!(
        session.read_with(cx, |session, _| session.phase().clone()),
        SessionPhase::Ready
    );

    // 3. Working -> Ready on Stop
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    fake.push(FakeTurn::Gated {
        initial: Script {
            steps: vec![Step::Emit(session_started_event("stoppable"))],
        },
        release: release_rx,
    });
    session.update(cx, |session, cx| session.send_message("long work", cx));
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| *session.phase() == SessionPhase::Working)
    });
    session.update(cx, |session, cx| session.stop(cx));
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| *session.phase() == SessionPhase::Ready)
    });
    drop(release_tx);

    // 4. Ready -> Offline(Ready) -> queue FIFO -> Reconnect -> Ready (AC-07.2)
    fake.push(FakeTurn::Script(Script {
        steps: vec![
            Step::Emit(session_started_event("fifo-1")),
            Step::Emit(done_event(DoneStatus::Completed, None)),
        ],
    }));
    fake.push(FakeTurn::Script(Script {
        steps: vec![
            Step::Emit(session_started_event("fifo-2")),
            Step::Emit(done_event(DoneStatus::Completed, None)),
        ],
    }));
    let requests_before_offline = fake.requests().len();
    session.update(cx, |session, cx| {
        session.mark_offline(cx);
        assert_eq!(
            *session.phase(),
            SessionPhase::Offline {
                previous: Box::new(SessionPhase::Ready)
            }
        );
        session.send_message("first offline prompt", cx);
        session.send_message("second offline prompt", cx);
    });
    cx.run_until_parked();
    assert_eq!(fake.requests().len(), requests_before_offline);
    assert_eq!(session.read_with(cx, |session, _| session.queue().len()), 2);

    session.update(cx, |session, cx| session.mark_online(cx));
    run_until(cx, |cx| {
        fake.requests().len() == requests_before_offline + 2
            && session.read_with(cx, |session, _| *session.phase() == SessionPhase::Ready)
    });
    let fifo_prompts: Vec<String> = fake.requests()[requests_before_offline..]
        .iter()
        .map(|request| request.prompt.clone())
        .collect();
    assert_eq!(
        fifo_prompts,
        vec!["first offline prompt", "second offline prompt"]
    );

    // 5. Working -> Offline(Working) -> Reconnect -> Ready
    fake.push(FakeTurn::Script(Script {
        steps: vec![
            Step::Emit(session_started_event("drop-net")),
            Step::Emit(AgentEvent::Error {
                message: "dns error: failed to lookup address".into(),
            }),
            Step::Emit(done_event(DoneStatus::Errored, None)),
        ],
    }));
    session.update(cx, |session, cx| session.send_message("net drop", cx));
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| {
            *session.phase()
                == SessionPhase::Offline {
                    previous: Box::new(SessionPhase::Working),
                }
        })
    });
    session.update(cx, |session, cx| session.mark_online(cx));
    assert_eq!(
        session.read_with(cx, |session, _| session.phase().clone()),
        SessionPhase::Ready
    );

    // 6. Ready -> Restricted -> Ready via TrustedWorktrees
    let trusted = cx.update(|cx| TrustedWorktrees::try_get_global(cx).expect("trust store"));
    trusted.update(cx, |trusted, cx| {
        trusted.restrict(
            worktrees.downgrade(),
            collections::HashSet::from_iter([PathTrust::Worktree(worktree_id)]),
            cx,
        );
    });
    assert_eq!(
        session.read_with(cx, |session, _| session.phase().clone()),
        SessionPhase::Restricted
    );
    trusted.update(cx, |trusted, cx| {
        trusted.trust(
            &worktrees,
            collections::HashSet::from_iter([PathTrust::Worktree(worktree_id)]),
            cx,
        );
    });
    assert_eq!(
        session.read_with(cx, |session, _| session.phase().clone()),
        SessionPhase::Ready
    );

    cx.update(|cx| scope.dispose(cx));
}

#[gpui::test]
async fn session_directory_passes_contract_and_checks_provider_review_and_limits(
    cx: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().expect("tempdir");
    let provider_status = install_fake_provider_status(cx);
    let store = new_store(directory.path(), cx);
    let (project, worktree, worktrees) = project_with_worktree(directory.path(), false, cx).await;
    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());

    let session_dir =
        cx.update(|cx| session_directory_for_store(store.clone(), Some(project.downgrade()), cx));
    let window_handle = cx.add_empty_window().window_handle();

    // D1: untrusted worktree refused with Restricted, creates no session.
    cx.update_window(window_handle, |_, window, cx| {
        let dir = session_dir.read(cx).0.clone();
        contract_tests::session_directory_untrusted(dir.as_ref(), window, cx)
            .expect("D1 untrusted contract");
    })
    .expect("window update");

    // Trust worktree, then register FakeProviderStatus with no Ready providers -> D2.
    let trusted = cx.update(|cx| TrustedWorktrees::try_get_global(cx).expect("trust store"));
    trusted.update(cx, |trusted, cx| {
        trusted.trust(
            &worktrees,
            collections::HashSet::from_iter([PathTrust::Worktree(worktree_id)]),
            cx,
        );
    });

    cx.update_window(window_handle, |_, window, cx| {
        let dir = session_dir.read(cx).0.clone();
        contract_tests::session_directory_without_provider(dir.as_ref(), window, cx)
            .expect("D2 no ready provider contract");
    })
    .expect("window update");

    // Make fake provider Ready and test D4 ConcurrencyLimit (Block + Queue) and D3 pending_review.
    let (release_first_tx, release_first_rx) = tokio::sync::oneshot::channel();
    let fake = ScriptedFakeHarness::new([
        FakeTurn::Gated {
            initial: Script {
                steps: vec![Step::Emit(session_started_event("slot-1"))],
            },
            release: release_first_rx,
        },
        FakeTurn::Script(Script {
            steps: vec![
                Step::Emit(session_started_event("slot-2")),
                Step::Emit(done_event(DoneStatus::Completed, None)),
            ],
        }),
    ]);
    let mut scope = EffectScope::default();
    cx.update(|cx| {
        register_fake_provider(fake.clone(), &mut scope, cx);
        provider_status.set(
            FAKE_PROFILE_ID,
            ProviderAvailability::Ready {
                version: Some("1.0.0".into()),
                account_masked: None,
            },
        );
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |content| {
                let agent_chat = content.namespace_mut::<AgentChatSettingsContent>();
                agent_chat.max_concurrent_sessions = Some(1);
                agent_chat.when_session_limit_reached = Some(SessionLimitBehavior::Block);
            });
        });
    });

    let first_handle = cx
        .update_window(window_handle, |_, window, cx| {
            let dir = session_dir.read(cx).0.clone();
            dir.start_turn(
                TurnRequest::new("first slot", TurnOrigin::Orbit),
                window,
                cx,
            )
            .expect("first turn starts")
        })
        .expect("window update");
    run_until(cx, |cx| {
        cx.read(|cx| session_dir.read(cx).0.phase(&first_handle, cx)) == Some(SessionPhase::Working)
    });

    // Block mode: refused with queued: false, no 2nd session created.
    let count_before_block = cx.read(|cx| session_dir.read(cx).0.sessions(cx).len());
    cx.update_window(window_handle, |_, window, cx| {
        let dir = session_dir.read(cx).0.clone();
        let result = dir.start_turn(
            TurnRequest::new("blocked slot", TurnOrigin::MoonBar),
            window,
            cx,
        );
        assert_eq!(
            result,
            Err(StartRefused::ConcurrencyLimit { queued: false })
        );
    })
    .expect("window update");
    assert_eq!(
        cx.read(|cx| session_dir.read(cx).0.sessions(cx).len()),
        count_before_block
    );

    // Queue mode: refused with queued: true, starts automatically when first finishes.
    cx.update(|cx| {
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |content| {
                content
                    .namespace_mut::<AgentChatSettingsContent>()
                    .when_session_limit_reached = Some(SessionLimitBehavior::Queue);
            });
        });
    });
    cx.update_window(window_handle, |_, window, cx| {
        let dir = session_dir.read(cx).0.clone();
        let result = dir.start_turn(
            TurnRequest::new("queued slot", TurnOrigin::InlineAsk),
            window,
            cx,
        );
        assert_eq!(result, Err(StartRefused::ConcurrencyLimit { queued: true }));
    })
    .expect("window update");
    assert_eq!(fake.requests().len(), 1);

    release_first_tx
        .send(Script {
            steps: vec![Step::Emit(done_event(DoneStatus::Completed, None))],
        })
        .ok();
    run_until(cx, |cx| {
        fake.requests().len() == 2
            && cx.read(|cx| {
                session_dir
                    .read(cx)
                    .0
                    .sessions(cx)
                    .iter()
                    .all(|summary| summary.phase == SessionPhase::Ready)
            })
    });
    assert_eq!(fake.requests()[1].prompt, "queued slot");

    // D3: pending_review from agent_changes flows into SessionSummary and AgentActivity::ToReview.
    cx.update(|cx| {
        let kernel = moon_kernel::init(cx);
        kernel
            .register(TestChangesPlugin {
                path: directory.path().join("lib.rs"),
                session_id: first_handle.0.clone(),
                second: false,
                label: "Fake".into(),
                worktree_id,
            })
            .expect("register changes");
        kernel
            .activate_plugin(&PluginId::new_static("test.changes"), cx)
            .expect("activate changes");
    });

    cx.read(|cx| {
        let summaries = session_dir.read(cx).0.sessions(cx);
        let first = summaries
            .iter()
            .find(|summary| summary.handle == first_handle)
            .expect("first session summary");
        assert_eq!(first.pending_review, 1);
        assert!(first.finished_while_away);
        assert_eq!(
            store
                .read(cx)
                .agent_activity_in(&[directory.path().to_path_buf()], cx),
            Some(AgentActivity::ToReview(1))
        );
    });

    cx.update(|cx| scope.dispose(cx));
}

#[gpui::test]
async fn agent_activity_merges_by_priority_and_sums_pending_reviews(cx: &mut TestAppContext) {
    assert_eq!(
        AgentActivity::ToReview(2).merge(AgentActivity::ToReview(3)),
        AgentActivity::ToReview(5)
    );
    assert_eq!(
        AgentActivity::ToReview(4).merge(AgentActivity::Working),
        AgentActivity::Working
    );
    assert_eq!(
        AgentActivity::Working.merge(AgentActivity::SignIn),
        AgentActivity::SignIn
    );
    assert_eq!(
        AgentActivity::SignIn.merge(AgentActivity::Error),
        AgentActivity::Error
    );
    assert_eq!(
        AgentActivity::Error.merge(AgentActivity::NeedsInput),
        AgentActivity::NeedsInput
    );

    let root = PathBuf::from("/workspace");
    let (_s1, _s2, _s3) = cx.update(|cx| {
        let s1 = workspace::register_agent_activity_provider(cx, |_, _| {
            Some(AgentActivity::ToReview(2))
        });
        let s2 = workspace::register_agent_activity_provider(cx, |_, _| {
            Some(AgentActivity::ToReview(3))
        });
        assert_eq!(
            workspace::project_agent_activity(std::slice::from_ref(&root), cx),
            Some(AgentActivity::ToReview(5))
        );
        let s3 = workspace::register_agent_activity_provider(cx, |_, _| Some(AgentActivity::Error));
        assert_eq!(
            workspace::project_agent_activity(std::slice::from_ref(&root), cx),
            Some(AgentActivity::Error)
        );
        (s1, s2, s3)
    });
}

#[gpui::test]
async fn session_directory_service_registers_with_plugin_and_focuses_chat(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_tokio::init(cx);
        workspace::AppState::test(cx);
        editor::init(cx);
        command_palette_hooks::init(cx);
        crate::init(None, cx);
    });
    assert!(cx.read(|cx| agent_spi::session_directory(cx).is_some()));

    let directory = tempfile::tempdir().expect("tempdir");
    let (project, _, _) = project_with_worktree(directory.path(), true, cx).await;
    let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
        workspace::MultiWorkspace::test_new(project.clone(), window, cx)
    });
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());

    let fake = ScriptedFakeHarness::new([FakeTurn::Script(Script {
        steps: vec![
            Step::Emit(session_started_event("focused")),
            Step::Emit(done_event(DoneStatus::Completed, None)),
        ],
    })]);
    let mut scope = EffectScope::default();
    cx.update(|_, cx| register_fake_provider(fake, &mut scope, cx));

    let handle = cx.update(|window, cx| {
        let dir = agent_spi::session_directory(cx).expect("registered session directory");
        let implementation = dir.read(cx).0.clone();
        let handle = implementation
            .start_turn(
                TurnRequest::new("hello workspace", TurnOrigin::Home).provider(FAKE_PROFILE_ID),
                window,
                cx,
            )
            .expect("start turn in workspace");
        implementation.focus(SessionTarget::Session(handle.clone()), window, cx);
        handle
    });
    cx.run_until_parked();

    workspace.read_with(cx, |workspace, cx| {
        let chats: Vec<_> = workspace.items_of_type::<crate::ChatView>(cx).collect();
        let docked = workspace
            .panel::<crate::ChatPanel>(cx)
            .and_then(|panel| panel.read(cx).active_chat(cx));
        let opened_id = chats
            .first()
            .or(docked.as_ref())
            .map(|chat| chat.read(cx).session().read(cx).metadata().id.clone());
        assert_eq!(opened_id.as_deref(), Some(handle.0.as_ref()));
    });

    cx.update(|_, cx| {
        scope.dispose(cx);
        SettingsStore::update_global(cx, |settings, cx| {
            settings.update_user_settings(cx, |content| {
                content.namespace_mut::<AgentChatSettingsContent>().enabled = Some(false);
            });
        });
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| agent_spi::session_directory(cx).is_none()));
}

#[gpui::test]
async fn a_saved_ask_mode_is_the_mode_of_the_next_run(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().expect("tempdir");
    let store = new_store(directory.path(), cx);
    let fake = ScriptedFakeHarness::new([]);
    let mut scope = EffectScope::default();
    cx.update(|cx| register_fake_provider(fake.clone(), &mut scope, cx));

    let ask = store.update(cx, |store, cx| {
        store.create_session(FAKE_PROFILE_ID, directory.path().to_path_buf(), cx)
    });
    let edit = store.update(cx, |store, cx| {
        store.create_session(FAKE_PROFILE_ID, directory.path().to_path_buf(), cx)
    });
    ask.update(cx, |session, cx| {
        session.set_agent_mode(agent_spi::AgentMode::Ask, cx)
    });
    edit.update(cx, |session, cx| session.update_metadata(|_| {}, cx));
    let ask_id = session_id(&ask, cx);
    let edit_id = session_id(&edit, cx);
    store.update(cx, |store, cx| store.finish_saving(cx)).await;
    drop(ask);
    drop(edit);
    drop(store);

    let store = new_store(directory.path(), cx);
    let ask = store
        .update(cx, |store, cx| store.open_saved_session(ask_id.into(), cx))
        .await
        .expect("ask session reopens");
    let edit = store
        .update(cx, |store, cx| store.open_saved_session(edit_id.into(), cx))
        .await
        .expect("edit session reopens");
    cx.run_until_parked();
    ask.read_with(cx, |session, _| {
        assert_eq!(session.agent_mode(), agent_spi::AgentMode::Ask)
    });
    edit.read_with(cx, |session, _| {
        assert_eq!(session.agent_mode(), agent_spi::AgentMode::Edit)
    });

    ask.update(cx, |session, cx| session.send_message("ask again", cx));
    run_until(cx, |_| {
        fake.recorded_modes().contains(&agent_spi::AgentMode::Ask)
    });
    assert_eq!(fake.recorded_modes(), vec![agent_spi::AgentMode::Ask]);
    ask.read_with(cx, |session, _| assert_eq!(session.runs_started, 1));
    edit.read_with(cx, |session, _| {
        assert_eq!(session.agent_mode(), agent_spi::AgentMode::Edit);
        assert_eq!(session.runs_started, 0);
    });
    cx.update(|cx| scope.dispose(cx));
}

#[gpui::test]
async fn approval_notification_response_focuses_tool_row(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_tokio::init(cx);
        workspace::AppState::test(cx);
        editor::init(cx);
        command_palette_hooks::init(cx);
        crate::init(None, cx);
    });

    let directory = tempfile::tempdir().expect("tempdir");
    let (project, _, _) = project_with_worktree(directory.path(), true, cx).await;
    let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
        workspace::MultiWorkspace::test_new(project.clone(), window, cx)
    });

    let fake = ScriptedFakeHarness::new([FakeTurn::Script(Script {
        steps: vec![
            Step::Emit(session_started_event("focused")),
            Step::Emit(done_event(DoneStatus::Completed, None)),
        ],
    })]);
    let mut scope = EffectScope::default();
    cx.update(|_, cx| register_fake_provider(fake, &mut scope, cx));

    let handle = cx.update(|window, cx| {
        let dir = agent_spi::session_directory(cx).expect("registered session directory");
        let implementation = dir.read(cx).0.clone();
        implementation
            .start_turn(
                TurnRequest::new("hello workspace", TurnOrigin::Home).provider(FAKE_PROFILE_ID),
                window,
                cx,
            )
            .expect("start turn in workspace")
    });
    let focused = Rc::new(RefCell::new(None));
    cx.update(|_, cx| {
        let focused = focused.clone();
        cx.on_action(move |action: &moon_actions::agent::FocusToolRow, _| {
            *focused.borrow_mut() = Some(action.clone());
        });
    });
    let tag = crate::notifications::approval_tag(handle.0.as_ref(), "tool-9");
    cx.simulate_system_notification_response(gpui::SystemNotificationResponse {
        tag: tag.into(),
        action_id: None,
    });
    cx.run_until_parked();

    assert_eq!(
        focused.borrow().as_ref(),
        Some(&moon_actions::agent::FocusToolRow {
            session_id: handle.0.to_string(),
            tool_use_id: "tool-9".into(),
        })
    );
    multi_workspace.read_with(cx, |multi, cx| {
        let workspace = multi.workspace();
        let chats: Vec<_> = workspace
            .read(cx)
            .items_of_type::<crate::ChatView>(cx)
            .collect();
        let docked = workspace
            .read(cx)
            .panel::<crate::ChatPanel>(cx)
            .and_then(|panel| panel.read(cx).active_chat(cx));
        let opened_id = chats
            .first()
            .or(docked.as_ref())
            .map(|chat| chat.read(cx).session().read(cx).metadata().id.clone());
        assert_eq!(opened_id.as_deref(), Some(handle.0.as_ref()));
    });
    cx.update(|_, cx| scope.dispose(cx));
}

/// Offers the model named after the version its executable reports.
#[cfg(unix)]
struct VersionedHarness {
    executable: PathBuf,
}

#[cfg(unix)]
#[async_trait]
impl Harness for VersionedHarness {
    fn id(&self) -> AgentProfileId {
        FAKE_PROFILE_ID
    }

    fn display_name(&self) -> &str {
        "Fake"
    }

    fn supports_steering(&self) -> bool {
        false
    }

    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }

    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[]
    }

    fn executable_path(&self) -> Option<PathBuf> {
        Some(self.executable.clone())
    }

    fn update_args(&self) -> &'static [&'static str] {
        &["update"]
    }

    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        let updated = self.executable.with_file_name("updated").exists();
        let id = if updated { "new-model" } else { "old-model" };
        Ok(vec![Model {
            id: id.into(),
            label: id.into(),
            description: None,
            reasoning_levels: Vec::new(),
            options: Vec::new(),
        }])
    }

    async fn run(
        &self,
        _: RunRequest,
        _: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        Err(HarnessError::Protocol("not used".into()))
    }
}

#[cfg(unix)]
#[gpui::test]
async fn updating_the_default_agent_on_launch_offers_its_new_models(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().expect("temporary directory");
    let executable = directory.path().join("agent");
    std::fs::write(
        &executable,
        "#!/bin/sh\n\
         if [ \"$1\" = update ]; then\n\
         printf '#!/bin/sh\\necho agent 2.0.0\\n' > \"$0.new\"; chmod +x \"$0.new\"; mv \"$0.new\" \"$0\"\n\
         touch \"$(dirname \"$0\")/updated\"\n\
         else echo agent 1.0.0; fi\n",
    )
    .expect("write fake agent");
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))
        .expect("make fake agent runnable");
    let store = new_store(&directory.path().join("sessions"), cx);
    let mut scope = EffectScope::default();
    cx.update(|cx| {
        let registry = agent_spi::ensure_agent_registry(cx);
        let descriptor = HarnessDescriptor::new(FAKE_PROFILE_ID, "Fake", move || {
            Arc::new(VersionedHarness {
                executable: executable.clone(),
            })
        });
        agent_spi::register_agent_profile_in(&registry, &mut scope, cx, descriptor);
    });
    update_chat_settings(cx, |content| {
        content.default_agent = Some(FAKE_PROFILE_ID.as_str().into())
    });
    let offers = |store: &AgentStore, id: &str| {
        store
            .models_discovered(&FAKE_PROFILE_ID)
            .is_some_and(|models| models.iter().any(|model| model.id == id))
    };

    store.update(cx, |store, cx| store.ensure_models(FAKE_PROFILE_ID, cx));
    run_until(cx, |cx| {
        store.read_with(cx, |store, _| offers(store, "old-model"))
    });
    store.update(cx, |store, cx| store.update_default_agent_if_due(cx));
    run_until(cx, |cx| {
        store.read_with(cx, |store, _| offers(store, "new-model"))
    });
}
