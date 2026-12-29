#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::{mpsc, oneshot};

use agent_harness::{
    AcpHarness, AgentEvent, AgentMode, CancellationToken, Harness,
    PermissionDecision, PermissionGate, PermissionMode, PermissionRequest,
    RunControls, RunRequest, Steer, ToolCall, UserInputAnswer,
};

fn harness() -> AcpHarness {
    with_fixture(AcpHarness::new(&plugin_agent_grok::GROK))
}

fn with_fixture(harness: AcpHarness) -> AcpHarness {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake-acp-agent.sh");
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        {
            eprintln!("could not mark fake-acp-agent.sh executable: {error}");
        }
    }
    harness
        .with_executable(path)
        .with_graces(Duration::from_millis(200), Duration::from_millis(200))
}

fn request(prompt: &str) -> RunRequest {
    RunRequest {
        prompt: prompt.into(),
        model: None,
        reasoning: None,
        model_options: serde_json::Map::new(),
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        permission: PermissionMode::Ask,
        resume: None,
        fork: None,
        attachments: Vec::new(),
        skills: Vec::new(),
        auto_compact_tokens: None,
        agent_options: Default::default(),
        drop_prompt: None,
        ephemeral: false,
        profile: None,
    }
}

fn controls(answer: &'static str) -> (RunControls, mpsc::Sender<Steer>, CancellationToken) {
    let (steer_tx, steer_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let decision = if answer.eq_ignore_ascii_case("Allow") {
        PermissionDecision::AllowOnce
    } else {
        PermissionDecision::Deny {
            reason: Some("denied by test".into()),
        }
    };
    let gate = Arc::new(agent_spi::FakePermissionGate::new([
        decision.clone(),
        decision.clone(),
        decision,
    ]));
    let controls = RunControls {
        request_input: Box::new(move |questions| {
            let (tx, rx) = oneshot::channel();
            let answers = questions
                .iter()
                .map(|question| UserInputAnswer {
                    question_id: question.id.clone(),
                    labels: vec![answer.into()],
                })
                .collect();
            tx.send(answers).ok();
            rx
        }),
        steering: steer_rx,
        interrupt: token.clone(),
        permission: tokio::sync::watch::channel(PermissionMode::Ask).1,
        mode: tokio::sync::watch::channel(AgentMode::Edit).1,
        permission_gate: Some(gate),
        session_id: "sess-acp-test".into(),
        trusted: true,
    };
    (controls, steer_tx, token)
}

async fn collect_until_done(
    stream: &mut futures::stream::BoxStream<
        'static,
        Result<AgentEvent, agent_harness::HarnessError>,
    >,
) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    while let Some(event) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("the fake agent answers in time")
    {
        let event = event.expect("no stream errors");
        let done = matches!(event, AgentEvent::Done { .. });
        events.push(event);
        if done {
            break;
        }
    }
    events
}

fn texts(events: &[AgentEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[gpui::test]
async fn transcript_replay_builds_pending_hunk_via_permission_gate(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    use std::{path::Path, rc::Rc};

    struct Resolver(PathBuf);
    impl agent_changes::disk_backend::PathResolver for Resolver {
        fn project_path(&self, abs_path: &Path, _: &gpui::App) -> Option<project::ProjectPath> {
            let relative = abs_path.strip_prefix(&self.0).ok()?;
            Some(project::ProjectPath {
                worktree_id: project::WorktreeId::from_usize(1),
                path: util::rel_path::RelPath::new(relative, util::paths::PathStyle::local())
                    .ok()?
                    .into_arc(),
            })
        }
        fn buffer(&self, _: &Path, _: &gpui::App) -> Option<text::BufferSnapshot> {
            None
        }
    }

    cx.executor().allow_parking();
    let workspace = tempfile::tempdir().expect("workspace");
    let data = tempfile::tempdir().expect("data");
    let file_path = workspace.path().join("a.rs");
    std::fs::write(&file_path, "line 1\nold line\nline 3\n").expect("seed file");
    let canonical_root = workspace.path().canonicalize().expect("canonical root");
    let canonical_file = file_path.canonicalize().expect("canonical file");

    let ledger =
        Arc::new(agent_changes::ledger::Ledger::open(data.path().join("ledger")).expect("ledger"));
    let restored = agent_changes::disk_backend::DiskBackend::load(&ledger).expect("load");
    let backend = cx
        .update(|cx| {
            agent_changes::disk_backend::DiskBackend::new(
                ledger,
                restored,
                Rc::new(Resolver(canonical_root.clone())),
                cx,
            )
        })
        .expect("backend");
    let tracker = cx.new(|_| agent_changes::AgentChangeTracker::new(Rc::new(backend)));
    let session = agent_changes::SessionKey {
        session_id: "sess-acp-hunk".into(),
        provider: plugin_agent_grok::GROK_PROFILE_ID,
        label: "Grok".into(),
    };
    let worktrees: Vec<Arc<Path>> = vec![canonical_root.clone().into()];
    tracker
        .update(cx, |tracker, cx| {
            tracker.begin_turn(session.clone(), &worktrees, cx)
        })
        .await
        .expect("begin turn");

    let (broker, mut approvals, captures) =
        agent_permissions::PermissionBroker::with_baseline_bridge();
    let broker = Arc::new(
        broker
            .with_allowlist(&canonical_root, &data.path().join("allowlist.db"))
            .expect("allowlist"),
    );
    let expected_session = session.clone();
    let _bridge = cx.update(|cx| {
        agent_permissions::run_baseline_bridge(
            captures,
            tracker.clone(),
            move |request: &PermissionRequest| {
                (request.session_id == expected_session.session_id.as_ref()
                    && request.provider == expected_session.provider)
                    .then(|| expected_session.clone())
            },
            cx,
        )
    });

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let run_mode = |mode: AgentMode, broker: Arc<dyn PermissionGate>, cwd: String| {
        let (tx, rx) = futures::channel::oneshot::channel();
        runtime.spawn(async move {
            let (mut ctrl, _steer, _token) = controls("Deny");
            ctrl.permission = tokio::sync::watch::channel(PermissionMode::Ask).1;
            ctrl.mode = tokio::sync::watch::channel(mode).1;
            ctrl.permission_gate = Some(broker);
            ctrl.session_id = "sess-acp-hunk".into();
            let mut req = request("edit-hunk");
            req.cwd = cwd;
            req.permission = PermissionMode::Ask;
            let mut stream = harness().run(req, ctrl).await.expect("run");
            let events = collect_until_done(&mut stream).await;
            let _ = tx.send(events);
        });
        rx
    };

    let ask_events = run_mode(
        AgentMode::Ask,
        broker.clone(),
        canonical_root.display().to_string(),
    )
    .await
    .expect("ask run");
    assert_eq!(texts(&ask_events), "denied");
    assert_eq!(
        std::fs::read_to_string(&canonical_file).expect("read"),
        "line 1\nold line\nline 3\n"
    );

    let edit_events = run_mode(
        AgentMode::Edit,
        broker.clone(),
        canonical_root.display().to_string(),
    )
    .await
    .expect("edit run");
    assert_eq!(texts(&edit_events), "edited");
    assert!(
        approvals.try_recv().is_err(),
        "in-workspace edit auto-allows after baseline"
    );

    let mut transcript = Vec::new();
    plugin_agent_fake::Transcript::record(&mut transcript, &edit_events).expect("record");
    let replayed = plugin_agent_fake::Transcript::replay(transcript.as_slice()).expect("replay");
    let tool_use_id = replayed
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolCall {
                id,
                call: ToolCall::EditFile { .. },
            } => Some(id.clone()),
            _ => None,
        })
        .expect("replayed EditFile tool call");
    assert_eq!(tool_use_id, "acp-edit-1");

    tracker.update(cx, |tracker, cx| {
        tracker.record_agent_write(&session, &canonical_file, Some(&tool_use_id), cx);
    });
    cx.executor().run_until_parked();

    let hunks = tracker.read_with(cx, |tracker, cx| {
        tracker.hunks(agent_changes::HunkFilter::Session(session.clone()), cx)
    });
    assert_eq!(hunks.len(), 1, "expected 1 pending hunk: {hunks:?}");
    assert_eq!(hunks[0].status, agent_changes::HunkStatus::Pending);
    assert_eq!(
        hunks[0].baseline_source,
        agent_changes::BaselineSource::PreWrite
    );
    assert_eq!(hunks[0].additions, 1);
    assert_eq!(hunks[0].deletions, 1);
    assert_eq!(
        hunks[0].baseline_range,
        text::Point::new(1, 0)..text::Point::new(2, 0)
    );
}

#[tokio::test]
async fn recorded_grok_transcript_replays_with_extension_notifications() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/recorded-grok.sh");
    let harness = AcpHarness::new(&plugin_agent_grok::GROK).with_executable(path);
    let (controls, _steering, _interrupt) = controls("Deny");
    let mut stream = harness
        .run(request("Reply with exactly the word: pong"), controls)
        .await
        .expect("run recorded Grok session");
    let events = collect_until_done(&mut stream).await;
    assert_eq!(texts(&events), "pong");
}
