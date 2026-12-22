use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use agent_changes::{
    AGENT_CHANGES_SERVICE, AgentChangeTracker, NewNote, NoteId, NoteKind, RejectReason,
    SESSION_CONVERSATIONS, SessionConversations, SessionConversationsBackend, SessionKey,
    TurnAccount, TurnId, TurnSummary, agent_changes, in_memory::InMemoryBackend,
};
use agent_spi::{AGENT_SESSION_DIRECTORY, FakeSessionDirectory, SessionDirectory};
use editor::Editor;
use gpui::{
    App, AppContext as _, Entity, SharedString, Task, TestAppContext, UpdateGlobal as _,
    VisualTestContext,
};
use language::{FakeLspAdapter, Point, rust_lang};
use moon_actions::{agent::AskFromMenu, code_graph::OpenCodeGraph};
use moon_kernel::{ForegroundServiceKey, Plugin, PluginContext, PluginId, PluginManifest};
use project::{FakeFs, Fs, Project};
use workspace::{MultiWorkspace, Workspace};

use crate::{
    CODE_GRAPH_PLUGIN_ID, CodeGraph, CodeGraphPlugin, SymbolsStatus,
    graph::{Group, Layer, MAX_NODES, Relation, layout},
    graph_view::{FocusState, NotesState},
    relations::{History, ServerState},
    symbols_status::server_line,
};

const BROKER: &str = "\
pub trait Gate {
    fn check(&self) -> bool;
}

pub struct Broker {
    open: bool,
}

impl Gate for Broker {
    fn check(&self) -> bool {
        policy(self.open)
    }
}

fn policy(open: bool) -> bool {
    open
}

fn far() -> bool {
    near()
}

fn near() -> bool {
    Broker { open: true }.check()
}
";
const USER: &str = "\
use crate::broker::Broker;

fn run(broker: &Broker) -> bool {
    broker.check()
}
";
const BROKER_PATH: &str = "/project/src/broker.rs";
const CHECK: &str = "impl Gate for Broker::check";

#[derive(Default)]
struct Conversations {
    withdrawn: RefCell<Vec<(String, NoteId)>>,
}

impl SessionConversationsBackend for Conversations {
    fn find_session(&self, _: Option<&str>, _: &[PathBuf], _: &App) -> Option<SessionKey> {
        None
    }
    fn turn_account(
        &self,
        _: &SessionKey,
        _: &TurnSummary,
        _: &[TurnSummary],
        _: &mut App,
    ) -> Task<Option<TurnAccount>> {
        Task::ready(None)
    }
    fn rewind_unavailable(
        &self,
        _: &SessionKey,
        _: &TurnSummary,
        _: &mut App,
    ) -> Task<Option<SharedString>> {
        Task::ready(None)
    }
    fn rewind(&self, _: &SessionKey, _: &TurnSummary, _: &mut App) -> Task<anyhow::Result<()>> {
        Task::ready(Ok(()))
    }
    fn undo_rewind(&self, _: &SessionKey, _: &mut App) -> Task<anyhow::Result<()>> {
        Task::ready(Ok(()))
    }
    fn tell_reject_reason(
        &self,
        _: &SessionKey,
        _: RejectReason,
        _: &mut App,
    ) -> Task<anyhow::Result<()>> {
        Task::ready(Ok(()))
    }
    fn withdraw_reject_reason(&self, session: &SessionKey, note: NoteId, _: &mut App) {
        self.withdrawn
            .borrow_mut()
            .push((session.session_id.to_string(), note));
    }
}

struct Services;

#[derive(Default)]
struct Backends {
    changes: Rc<InMemoryBackend>,
    conversations: Rc<Conversations>,
}

const BACKENDS: ForegroundServiceKey<Backends> =
    ForegroundServiceKey::new("test.code_graph_backends");

const SERVICES: PluginId = PluginId::new_static("test.code_graph_services");

impl Plugin for Services {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(SERVICES, "Test services".into())
            .provides_foreground(&BACKENDS)
            .provides_foreground(&AGENT_CHANGES_SERVICE)
            .provides_foreground(&SESSION_CONVERSATIONS)
            .provides_foreground(&AGENT_SESSION_DIRECTORY)
    }

    fn activate(&self, context: &mut PluginContext<'_>, cx: &mut App) -> anyhow::Result<()> {
        let backends = Backends::default();
        let changes = backends.changes.clone();
        let conversations = backends.conversations.clone();
        let backends = cx.new(|_| backends);
        context.provide_foreground(&BACKENDS, backends)?;
        let tracker = cx.new(|_| AgentChangeTracker::new(changes));
        context.provide_foreground(&AGENT_CHANGES_SERVICE, tracker)?;
        let conversations = cx.new(|_| SessionConversations(conversations));
        context.provide_foreground(&SESSION_CONVERSATIONS, conversations)?;
        let directory = cx.new(|_| SessionDirectory(Rc::<FakeSessionDirectory>::default()));
        context.provide_foreground(&AGENT_SESSION_DIRECTORY, directory)?;
        Ok(())
    }
}

struct Fixture<'a> {
    changes: Rc<InMemoryBackend>,
    conversations: Rc<Conversations>,
    project: Entity<Project>,
    workspace: Entity<Workspace>,
    server: Option<lsp::FakeLanguageServer>,
    cx: &'a mut VisualTestContext,
}

#[derive(Clone, Copy, PartialEq)]
enum Lsp {
    None,
    WithoutCalls,
    Full,
}

fn uri(path: &str) -> lsp::Uri {
    lsp::Uri::from_file_path(path).expect("uri")
}

fn line_range(line: u32, start: u32, end: u32) -> lsp::Range {
    lsp::Range::new(
        lsp::Position::new(line, start),
        lsp::Position::new(line, end),
    )
}

fn call_item(name: &str, line: u32) -> lsp::CallHierarchyItem {
    lsp::CallHierarchyItem {
        name: name.into(),
        kind: lsp::SymbolKind::FUNCTION,
        tags: None,
        detail: None,
        uri: uri(BROKER_PATH),
        range: line_range(line, 0, 10),
        selection_range: line_range(line, 3, 3 + name.len() as u32),
        data: None,
    }
}

/// `check` is called by `near`, which is called by `far`, and calls `policy`. Its name is also
/// used in `user.rs`, once in an import and once in `run`.
fn answer_like_a_server(server: &mut lsp::FakeLanguageServer) {
    server.set_request_handler::<lsp::request::CallHierarchyPrepare, _, _>(
        |params, _| async move {
            let position = params.text_document_position_params.position;
            Ok(Some(vec![call_item("check", position.line)]))
        },
    );
    server.set_request_handler::<lsp::request::CallHierarchyIncomingCalls, _, _>(
        |params, _| async move {
            let from = match params.item.name.as_str() {
                "check" => call_item("near", 22),
                "near" => call_item("far", 18),
                _ => return Ok(Some(Vec::new())),
            };
            Ok(Some(vec![lsp::CallHierarchyIncomingCall {
                from,
                from_ranges: Vec::new(),
            }]))
        },
    );
    server.set_request_handler::<lsp::request::CallHierarchyOutgoingCalls, _, _>(
        |params, _| async move {
            Ok(Some(match params.item.name.as_str() {
                "check" => vec![lsp::CallHierarchyOutgoingCall {
                    to: call_item("policy", 14),
                    from_ranges: Vec::new(),
                }],
                _ => Vec::new(),
            }))
        },
    );
    server.set_request_handler::<lsp::request::GotoImplementation, _, _>(|_, _| async move {
        Ok(Some(lsp::GotoDefinitionResponse::Array(vec![
            lsp::Location::new(uri(BROKER_PATH), line_range(8, 14, 20)),
        ])))
    });
    server.set_request_handler::<lsp::request::References, _, _>(|params, _| async move {
        let mut places = vec![
            lsp::Location::new(uri(BROKER_PATH), line_range(23, 26, 31)),
            lsp::Location::new(uri("/project/src/user.rs"), line_range(0, 19, 25)),
            lsp::Location::new(uri("/project/src/user.rs"), line_range(3, 11, 16)),
        ];
        if params.text_document_position.position.line == 0 {
            places.push(lsp::Location::new(uri(BROKER_PATH), line_range(8, 5, 9)));
        }
        Ok(Some(places))
    });
}

fn set_up(cx: &mut TestAppContext) -> (Rc<InMemoryBackend>, Rc<Conversations>) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
        crate::init(cx).expect("start the code graph");
        let kernel = moon_kernel::init(cx);
        kernel.register(Services).expect("register services");
        kernel
            .activate_plugin(&SERVICES, cx)
            .expect("activate services");
        let keys = settings::KeymapFile::load_asset_allow_partial_failure(
            "keymaps/default-linux.json",
            cx,
        )
        .expect("keymap");
        cx.bind_keys(keys);
        let backends = kernel.try_foreground(&BACKENDS).expect("test backends");
        let backends = backends.read(cx);
        let changes = backends.changes.clone();
        changes.set_file(BROKER_PATH, Some(BROKER));
        (changes, backends.conversations.clone())
    })
}

async fn fixture(server: Lsp, cx: &mut TestAppContext) -> Fixture<'_> {
    let (changes, conversations) = set_up(cx);
    let files = FakeFs::new(cx.executor());
    files
        .insert_tree(
            "/project",
            serde_json::json!({
                "src": {
                    "broker.rs": BROKER,
                    "broker_tests.rs": "fn covers() {}\n",
                    "user.rs": USER,
                },
                "notes.txt": "plain\n",
            }),
        )
        .await;
    let project = Project::test(files, [Path::new("/project")], cx).await;
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(rust_lang());
    let mut servers = (server != Lsp::None).then(|| {
        languages.register_fake_lsp(
            "Rust",
            FakeLspAdapter {
                name: "fake-analyzer",
                capabilities: lsp::ServerCapabilities {
                    implementation_provider: Some(lsp::ImplementationProviderCapability::Simple(
                        true,
                    )),
                    references_provider: Some(lsp::OneOf::Left(true)),
                    call_hierarchy_provider: (server == Lsp::Full)
                        .then_some(lsp::CallHierarchyServerCapability::Simple(true)),
                    ..Default::default()
                },
                initializer: Some(Box::new(answer_like_a_server)),
                ..Default::default()
            },
        )
    });
    let (multi_workspace, cx) = cx.add_window_view({
        let project = project.clone();
        |window, cx| MultiWorkspace::test_new(project, window, cx)
    });
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
    let mut fixture = Fixture {
        changes,
        conversations,
        project,
        workspace,
        server: None,
        cx,
    };
    fixture
        .open("/project/src/broker.rs", Point::new(9, 8))
        .await;
    if let Some(servers) = &mut servers {
        fixture.server = futures::StreamExt::next(servers).await;
    }
    fixture.cx.run_until_parked();
    fixture
}

impl Fixture<'_> {
    async fn open(&mut self, path: &str, cursor: Point) {
        let editor = self
            .workspace
            .update_in(self.cx, |workspace, window, cx| {
                workspace.open_abs_path(PathBuf::from(path), Default::default(), window, cx)
            })
            .await
            .expect("open a file")
            .downcast::<Editor>()
            .expect("editor");
        editor.update_in(self.cx, |editor, window, cx| {
            editor.go_to_singleton_buffer_point(cursor, window, cx)
        });
        self.cx.run_until_parked();
    }

    fn show(&mut self) -> Entity<CodeGraph> {
        self.cx.dispatch_action(OpenCodeGraph);
        self.settle();
        self.workspace
            .read_with(self.cx, |workspace, cx| {
                workspace.active_item_as::<CodeGraph>(cx)
            })
            .expect("the code graph is in front")
    }

    /// Edits are followed with a delay.
    fn settle(&mut self) {
        self.cx.run_until_parked();
        self.cx.executor().advance_clock(Duration::from_secs(1));
        self.cx.run_until_parked();
    }

    async fn note(&mut self, symbol: &str, body: &str) -> NoteId {
        let session = SessionKey {
            session_id: "chat".into(),
            provider: "fake".into(),
            label: "Fake".into(),
        };
        let tracker = self.cx.read(|cx| agent_changes(cx).expect("tracker"));
        let turn: TurnId = tracker
            .update(self.cx, |tracker, cx| {
                tracker.begin_turn(session.clone(), &[], cx)
            })
            .await
            .expect("turn");
        let note = NewNote {
            project_root: "/project".into(),
            symbol_path: symbol.into(),
            abs_path: BROKER_PATH.into(),
            kind: NoteKind::RejectReason,
            body: body.into(),
            session: Some(session),
            turn: Some(turn),
        };
        tracker
            .read_with(self.cx, |tracker, cx| tracker.add_note(note, cx))
            .await
            .expect("add a note")
    }

    fn labels(&mut self, graph: &Entity<CodeGraph>, group: Group) -> Vec<(String, u32)> {
        graph.read_with(self.cx, |graph, _| {
            graph
                .edges()
                .iter()
                .filter(|edge| edge.group == group)
                .map(|edge| (edge.node.label.to_string(), edge.hop))
                .collect()
        })
    }

    fn title(&mut self, graph: &Entity<CodeGraph>) -> String {
        graph.read_with(self.cx, |graph, _| {
            graph
                .focused()
                .expect("a focused symbol")
                .title()
                .to_string()
        })
    }
}

fn near(label: &str) -> (String, u32) {
    (label.to_owned(), 1)
}

#[gpui::test]
async fn three_layers_come_together_around_the_symbol_at_the_cursor(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::Full, cx).await;
    fixture.note(CHECK, "Policy decides, not the gate").await;
    let graph = fixture.show();

    assert_eq!(fixture.title(&graph), "Broker/check");
    assert_eq!(fixture.labels(&graph, Group::Callers), [near("near")]);
    assert_eq!(fixture.labels(&graph, Group::Callees), [near("policy")]);
    // `near` is already a caller, so only the other place counts as a reference.
    assert_eq!(fixture.labels(&graph, Group::References), [near("run")]);
    assert_eq!(fixture.labels(&graph, Group::Imports), [near("user.rs")]);
    assert_eq!(
        fixture.labels(&graph, Group::CandidateTests),
        [near("broker_tests.rs")]
    );
    assert_eq!(
        fixture.labels(&graph, Group::RejectNotes),
        [near("1 note · turn 1")]
    );
    graph.read_with(fixture.cx, |graph, _| {
        let structure = graph.structure.as_ref().expect("structure");
        assert_eq!(structure.server, ServerState::Ready("fake-analyzer".into()));
        assert!(matches!(graph.history, Some(History::NoRepository)));
    });

    let drawn = |fixture: &mut Fixture, relation: Relation| {
        graph.read_with(fixture.cx, |graph, _| {
            layout(&graph.edges(), &graph.filters, 740.0)
                .nodes
                .iter()
                .filter(|node| node.group.relation() == relation)
                .count()
        })
    };
    assert_eq!(drawn(&mut fixture, Relation::RejectedByYou), 1);
    graph.update(fixture.cx, |graph, cx| {
        graph.toggle_layer(Layer::Decisions, cx);
        graph.toggle_relation(Relation::Calls, cx);
        graph.toggle_relation(Relation::Imports, cx);
    });
    fixture.cx.run_until_parked();
    assert_eq!(drawn(&mut fixture, Relation::RejectedByYou), 0);
    assert_eq!(drawn(&mut fixture, Relation::Calls), 0);
    assert_eq!(drawn(&mut fixture, Relation::Imports), 1);
}

#[gpui::test]
async fn an_implementation_is_not_also_a_reference(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::WithoutCalls, cx).await;
    fixture.open(BROKER_PATH, Point::new(0, 11)).await;
    let graph = fixture.show();
    assert_eq!(fixture.title(&graph), "Gate");
    assert_eq!(fixture.labels(&graph, Group::Implements), [near("Broker")]);
    assert_eq!(
        fixture.labels(&graph, Group::References),
        [near("near"), near("run")]
    );
}

#[gpui::test]
async fn the_depth_keys_follow_calls_further(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::Full, cx).await;
    let graph = fixture.show();
    assert_eq!(fixture.labels(&graph, Group::Callers), [near("near")]);
    fixture.cx.simulate_keystrokes("=");
    fixture.settle();
    assert_eq!(
        fixture.labels(&graph, Group::Callers),
        [near("near"), ("far".to_owned(), 2)]
    );
    fixture.cx.simulate_keystrokes("= = =");
    fixture.settle();
    graph.read_with(fixture.cx, |graph, _| assert_eq!(graph.filters.depth, 3));
    fixture.cx.simulate_keystrokes("- - - -");
    fixture.settle();
    graph.read_with(fixture.cx, |graph, _| assert_eq!(graph.filters.depth, 1));
    assert_eq!(fixture.labels(&graph, Group::Callers), [near("near")]);
}

#[gpui::test]
async fn it_reads_again_when_the_server_is_done_but_not_after_its_own_questions(
    cx: &mut TestAppContext,
) {
    let mut fixture = fixture(Lsp::Full, cx).await;
    let server = fixture.server.take().expect("server");
    let asked = Arc::new(AtomicUsize::new(0));
    server.set_request_handler::<lsp::request::References, _, _>({
        let asked = asked.clone();
        move |_, _| {
            asked.fetch_add(1, Ordering::SeqCst);
            async move { Ok(None) }
        }
    });
    let asked = || asked.load(Ordering::SeqCst);

    server.start_progress("indexing").await;
    fixture.cx.run_until_parked();
    let graph = fixture.show();
    graph.read_with(fixture.cx, |graph, _| {
        let structure = graph.structure.as_ref().expect("structure");
        assert_eq!(
            structure.server,
            ServerState::Working("fake-analyzer".into())
        );
    });
    assert_eq!(asked(), 1);

    server.end_progress("indexing");
    fixture.settle();
    assert_eq!(asked(), 2);
    for _ in 0..3 {
        server.start_progress("finding references").await;
        server.end_progress("finding references");
        fixture.settle();
    }
    let asked_soon_after = asked();
    assert!(asked_soon_after <= 3, "{asked_soon_after}");

    fixture.cx.executor().advance_clock(Duration::from_secs(60));
    server.start_progress("indexing").await;
    server.end_progress("indexing");
    fixture.settle();
    assert_eq!(asked(), asked_soon_after + 1);
}

#[gpui::test]
async fn a_symbol_is_found_by_name_and_opened(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::Full, cx).await;
    let graph = fixture.show();
    fixture.cx.simulate_keystrokes("ctrl-f");
    fixture.cx.simulate_input("poli-cy");
    fixture.settle();
    graph.read_with(fixture.cx, |graph, cx| {
        assert_eq!(
            graph.search.read(cx).text(cx),
            "poli-cy",
            "`-` is text here"
        );
        assert_eq!(graph.filters.depth, 1);
        assert_eq!(graph.results.as_deref(), Some(&[][..]));
    });
    fixture.cx.simulate_keystrokes("ctrl-a");
    fixture.cx.simulate_input("polic");
    fixture.settle();
    fixture.cx.simulate_keystrokes("enter");
    fixture.settle();
    assert_eq!(fixture.title(&graph), "policy");

    // Enter outside of the field opens the definition.
    fixture.cx.simulate_keystrokes("enter");
    fixture.settle();
    let row = fixture.workspace.update(fixture.cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .expect("an editor is in front")
            .update(cx, |editor, cx| {
                let map = editor.display_snapshot(cx);
                editor.selections.newest::<Point>(&map).head().row
            })
    });
    assert_eq!(row, 14);
}

#[gpui::test]
async fn forgetting_a_note_removes_it_everywhere(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::None, cx).await;
    let id = fixture.note(CHECK, "Too clever").await;
    let graph = fixture.show();
    assert_eq!(fixture.labels(&graph, Group::RejectNotes).len(), 1);
    graph.update(fixture.cx, |graph, cx| graph.forget_note(id, cx));
    fixture.settle();
    assert!(fixture.labels(&graph, Group::RejectNotes).is_empty());
    let left = fixture
        .cx
        .read(|cx| agent_changes(cx).expect("tracker"))
        .read_with(fixture.cx, |tracker, cx| {
            tracker.notes_for_project(Path::new("/project"), cx)
        })
        .await
        .expect("notes");
    assert!(left.is_empty());
    assert_eq!(
        *fixture.conversations.withdrawn.borrow(),
        [("chat".to_owned(), id)],
        "a reason the agent was not told yet is withdrawn"
    );
}

#[gpui::test]
async fn old_notes_are_marked(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::None, cx).await;
    let kept = fixture.note(CHECK, "Still here").await;
    let orphan = fixture.note("removed_function", "Its symbol is gone").await;
    let graph = fixture.show();
    let notes = |fixture: &mut Fixture| {
        graph.read_with(fixture.cx, |graph, _| {
            let NotesState::Read(notes) = &graph.notes else {
                panic!("the notes are read");
            };
            let marks = |notes: &[agent_changes::OverlayNote]| {
                notes
                    .iter()
                    .map(|note| (note.id, note.stale))
                    .collect::<Vec<_>>()
            };
            (notes.project, marks(&notes.here), marks(&notes.orphaned))
        })
    };
    assert_eq!(
        notes(&mut fixture),
        (2, vec![(kept, false)], vec![(orphan, true)])
    );
    fixture
        .changes
        .set_file(BROKER_PATH, Some("fn other() {}\n"));
    fixture.show();
    fixture.open("/project/notes.txt", Point::zero()).await;
    fixture.open(BROKER_PATH, Point::new(9, 8)).await;
    fixture.show();
    assert_eq!(
        notes(&mut fixture),
        (2, vec![(kept, true)], vec![(orphan, true)])
    );
}

#[gpui::test]
async fn without_a_language_server_the_other_layers_still_show(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::None, cx).await;
    let graph = fixture.show();
    assert_eq!(fixture.title(&graph), "Broker/check");
    graph.read_with(fixture.cx, |graph, _| {
        let structure = graph.structure.as_ref().expect("structure");
        assert_eq!(structure.server, ServerState::Missing);
    });
    assert!(fixture.labels(&graph, Group::Callers).is_empty());
    assert_eq!(
        fixture.labels(&graph, Group::CandidateTests),
        [near("broker_tests.rs")]
    );
}

#[gpui::test]
async fn a_server_without_call_hierarchy_still_gives_references(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::WithoutCalls, cx).await;
    let graph = fixture.show();
    graph.read_with(fixture.cx, |graph, _| {
        let structure = graph.structure.as_ref().expect("structure");
        assert!(!structure.calls_supported);
        assert_eq!(structure.problem, None);
    });
    assert!(fixture.labels(&graph, Group::Callers).is_empty());
    assert_eq!(
        fixture.labels(&graph, Group::References),
        [near("near"), near("run")]
    );
}

#[gpui::test]
async fn it_opens_empty_without_a_file_and_whole_files_can_be_focused(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::None, cx).await;
    fixture
        .workspace
        .update_in(fixture.cx, |workspace, window, cx| {
            let pane = workspace.active_pane().clone();
            pane.update(cx, |pane, cx| {
                pane.close_active_item(&Default::default(), window, cx)
            })
        })
        .await
        .expect("close the file");
    let graph = fixture.show();
    graph.read_with(fixture.cx, |graph, _| {
        assert!(matches!(graph.focus, FocusState::Nothing));
        assert!(graph.edges().is_empty());
    });

    fixture
        .open("/project/src/broker.rs", Point::new(3, 0))
        .await;
    fixture.cx.dispatch_action(OpenCodeGraph);
    fixture.cx.run_until_parked();
    fixture.settle();
    assert_eq!(fixture.title(&graph), "broker.rs");
    let tabs = fixture.workspace.read_with(fixture.cx, |workspace, cx| {
        workspace.items_of_type::<CodeGraph>(cx).count()
    });
    assert_eq!(tabs, 1, "the tab is used again");
}

#[gpui::test]
async fn the_symbol_is_followed_while_the_code_changes(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::None, cx).await;
    let graph = fixture.show();
    let buffer = graph.read_with(fixture.cx, |graph, _| {
        graph.focused().expect("focus").buffer.clone()
    });
    buffer.update(fixture.cx, |buffer, cx| {
        buffer.edit([(0..0, "// one\n// two\n")], None, cx)
    });
    fixture.settle();
    let line = graph.read_with(fixture.cx, |graph, _| {
        graph
            .focused()
            .and_then(|focus| Some(focus.symbol.as_ref()?.start_line))
    });
    assert_eq!(line, Some(12));
    buffer.update(fixture.cx, |buffer, cx| {
        buffer.set_text("fn other() {}\n", cx)
    });
    fixture.settle();
    graph.read_with(fixture.cx, |graph, _| {
        let FocusState::Failed(reason) = &graph.focus else {
            panic!("the symbol is gone");
        };
        assert_eq!(reason, "Broker/check is no longer in broker.rs.");
    });
}

#[gpui::test]
async fn asking_attaches_the_symbol(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::None, cx).await;
    let asked = Rc::new(RefCell::new(Vec::new()));
    fixture.workspace.update(fixture.cx, |workspace, _| {
        let asked = asked.clone();
        workspace.register_action(move |_, action: &AskFromMenu, _, _| {
            asked.borrow_mut().push(action.clone());
        });
    });
    let graph = fixture.show();
    graph.read_with(fixture.cx, |graph, cx| {
        assert_eq!(graph.agent_name(cx), None, "no chat takes the question");
    });
    fixture.cx.update(|_, cx| {
        moon_actions::agent::set_menu_availability(|_| true, cx);
    });
    graph.read_with(fixture.cx, |graph, cx| {
        assert!(graph.agent_name(cx).is_some());
    });
    graph.update_in(fixture.cx, |graph, window, cx| graph.ask_agent(window, cx));
    fixture.cx.run_until_parked();
    let [
        AskFromMenu::Symbol {
            display_path,
            start_line,
            end_line,
            source,
            ..
        },
    ] = &asked.borrow()[..]
    else {
        panic!("one question about a symbol");
    };
    assert_eq!(
        (display_path.as_str(), *start_line, *end_line),
        ("src/broker.rs", 10, 12)
    );
    assert!(source.contains("policy(self.open)") && !source.contains("struct"));
}

#[gpui::test]
async fn many_callers_stay_within_the_bound(cx: &mut TestAppContext) {
    let mut fixture = fixture(Lsp::Full, cx).await;
    let graph = fixture.show();
    graph.update(fixture.cx, |graph, cx| {
        let structure = graph.structure.as_mut().expect("structure");
        let caller = structure.edges[0].clone();
        structure.edges.extend(vec![caller; 5000]);
        graph.expand(Group::Callers, cx);
    });
    fixture.cx.run_until_parked();
    graph.read_with(fixture.cx, |graph, _| {
        let scene = layout(&graph.edges(), &graph.filters, 740.0);
        assert!(scene.nodes.len() < MAX_NODES);
        assert!(scene.total > 5000);
    });
}

#[gpui::test]
async fn history_comes_from_the_local_repository(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    set_up(cx);
    let directory = tempfile::tempdir().expect("directory");
    let root = directory.path().canonicalize().expect("path");
    let git = async |arguments: &[&str]| {
        let output = util::command::new_command("git")
            .current_dir(&root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(arguments)
            .output()
            .await
            .expect("run git");
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q"]).await;
    for (number, files) in [
        &["a.rs", "b.rs"][..],
        &["a.rs", "b.rs", "c.rs"],
        &["a.rs"],
        &["c.rs"],
    ]
    .into_iter()
    .enumerate()
    {
        for file in files {
            std::fs::write(root.join(file), format!("fn f{number}() {{}}\n")).expect("write");
        }
        git(&["add", "."]).await;
        git(&["commit", "-qm", "change"]).await;
    }
    let files: Arc<dyn Fs> = Arc::new(fs::RealFs::new(None, cx.executor()));
    let project = Project::test(files, [root.as_path()], cx).await;
    project
        .update(cx, |project, cx| project.git_scans_complete(cx))
        .await;
    let path = project.read_with(cx, |project, cx| {
        project
            .find_project_path(root.join("a.rs"), cx)
            .expect("path")
    });
    let history = crate::relations::read_history(&project, &path, &mut cx.to_async()).await;
    let History::Read { commits, together } = history else {
        panic!("the history is read");
    };
    let together: Vec<_> = together
        .iter()
        .map(|changed| (changed.path.path.as_unix_str().to_owned(), changed.commits))
        .collect();
    assert_eq!(commits, 3);
    assert_eq!(together, [("b.rs".to_owned(), 2)]);
}

#[gpui::test]
async fn the_status_bar_opens_the_symbols_popover(cx: &mut TestAppContext) {
    let fixture = fixture(Lsp::Full, cx).await;
    let buffer = fixture.workspace.read_with(fixture.cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .and_then(|editor| editor.read(cx).active_buffer(cx))
            .expect("buffer")
    });
    let project = fixture.project.clone();
    let state = fixture
        .cx
        .update(|_, cx| crate::relations::server_state(&project, &buffer, cx));
    assert_eq!(server_line(&state), "fake-analyzer · ready");
    assert_eq!(server_line(&ServerState::Missing), "none");

    fixture
        .workspace
        .update_in(fixture.cx, |workspace, window, cx| {
            workspace_spi::initialize_status_items(workspace, window, cx)
        });
    fixture.cx.run_until_parked();
    let status = fixture.workspace.read_with(fixture.cx, |workspace, cx| {
        workspace
            .status_bar()
            .read(cx)
            .item_of_type::<SymbolsStatus>()
            .expect("the status item")
    });
    status.update_in(fixture.cx, |status, window, cx| {
        assert!(status.shown(cx));
        status.menu.show(window, cx);
    });
    fixture.cx.run_until_parked();
    status.read_with(fixture.cx, |status, _| assert!(status.menu.is_deployed()));

    fixture.cx.update(|_, cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.status_bar.get_or_insert_default().symbols_button = Some(false);
            });
        });
    });
    status.read_with(fixture.cx, |status, cx| assert!(!status.shown(cx)));
}

#[gpui::test]
fn it_leaves_nothing_behind_when_it_is_turned_off(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
        let kernel = moon_kernel::init(cx);
        kernel.register(CodeGraphPlugin).expect("register");
        moon_kernel::verify_plugin_reversibility(&kernel, &CODE_GRAPH_PLUGIN_ID, |_, _| Ok(()), cx)
            .expect("reversible");
    });
}
