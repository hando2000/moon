use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use agent_changes::{
    NoteId, NoteKind, OverlayNote, SessionKey, agent_changes, session_conversations,
};
use agent_symbols::file_symbols;
use anyhow::{Context as _, Result};
use editor::{Editor, EditorEvent};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, FocusHandle, Focusable, Pixels,
    ScrollHandle, SharedString, Size, Subscription, Task, TaskExt as _, WeakEntity, Window,
};
use language::{Buffer, BufferEvent, Point};
use moon_actions::{agent::AskFromMenu, code_graph::OpenCodeGraph};
use project::{
    LspStoreEvent, Project,
    lsp_store::{OpenLspBufferHandle, SymbolLocation},
};
use ui::{Icon, IconName};
use util::ResultExt as _;
use workspace::{Item, Workspace};

use crate::{
    DecreaseDepth, FindSymbol, IncreaseDepth,
    graph::{Edge, Filters, Group, Layer, Node, Relation, Target},
    relations::{
        self, Focus, History, ServerState, Structure, display_name, read_history, read_structure,
    },
};

const MAX_RESULTS: usize = 12;
const SEARCH_DELAY: Duration = Duration::from_millis(150);
/// The code changes with every key, and asking the server again takes longer than that.
const REFRESH_DELAY: Duration = Duration::from_millis(800);
/// Work a server ends this soon after an answer was the work of answering.
const OWN_WORK: Duration = Duration::from_secs(2);
/// More source than this is named by its lines only.
const MAX_ASKED_BYTES: usize = 32 * 1024;

pub(crate) enum FocusState {
    /// The graph was opened with the cursor in no file.
    Nothing,
    Finding,
    Failed(SharedString),
    Ready(Focus),
}

/// Servers report the questions the graph asks as work too, so not every end of work means that
/// they know more now.
#[derive(Clone, Copy)]
enum LastRead {
    Unfinished { ready: bool },
    Finished { ready: bool, at: Instant },
}

/// The person's notes, as far as they concern the focused symbol.
#[derive(Default)]
pub(crate) struct Notes {
    /// Every note of the project, wherever it is.
    pub(crate) project: usize,
    pub(crate) here: Vec<OverlayNote>,
    /// Notes in this file whose symbol is gone. Nothing else in the graph leads to them.
    pub(crate) orphaned: Vec<OverlayNote>,
}

pub(crate) enum NotesState {
    Loading,
    Unavailable,
    Read(Notes),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SearchHit {
    pub(crate) label: SharedString,
    pub(crate) detail: SharedString,
    pub(crate) target: Target,
}

pub struct CodeGraph {
    pub(crate) workspace: WeakEntity<Workspace>,
    pub(crate) project: Entity<Project>,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) focus: FocusState,
    pub(crate) structure: Option<Structure>,
    pub(crate) notes: NotesState,
    pub(crate) note_error: Option<SharedString>,
    pub(crate) history: Option<History>,
    pub(crate) filters: Filters,
    pub(crate) search: Entity<Editor>,
    /// What the field held when the search last followed the focused symbol.
    search_title: SharedString,
    pub(crate) results: Option<Vec<SearchHit>>,
    pub(crate) selected_result: usize,
    pub(crate) scroll: ScrollHandle,
    /// The size of the canvas in the last frame.
    pub(crate) viewport: Size<Pixels>,
    pub(crate) center_pending: bool,
    // Keeps the focused file open in its language server.
    _lsp_handle: Option<OpenLspBufferHandle>,
    _buffer_events: Option<Subscription>,
    focus_task: Task<()>,
    structure_task: Task<()>,
    last_read: LastRead,
    notes_task: Task<()>,
    history_task: Task<()>,
    refresh_task: Task<()>,
    search_task: Task<()>,
    forgetting: HashMap<NoteId, Task<()>>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let cursor = workspace.active_item_as::<Editor>(cx).and_then(|editor| {
        let editor = editor.read(cx);
        let head = editor.selections.newest_anchor().head();
        editor.buffer().read(cx).text_anchor_for_position(head, cx)
    });
    let graph = match workspace.item_of_type::<CodeGraph>(cx) {
        Some(graph) => graph,
        None => {
            let project = workspace.project().clone();
            let owner = cx.weak_entity();
            let graph = cx.new(|cx| CodeGraph::new(owner, project, window, cx));
            workspace.add_item_to_active_pane(Box::new(graph.clone()), None, true, window, cx);
            graph
        }
    };
    workspace.activate_item(&graph, true, true, window, cx);
    if let Some((buffer, position)) = cursor {
        graph.update(cx, |graph, cx| {
            graph.focus_cursor(buffer, position, window, cx)
        });
    }
}

fn session_of(note: &OverlayNote) -> Option<SessionKey> {
    let (provider, id) = note.session.as_ref()?.split_once('/')?;
    Some(SessionKey {
        session_id: id.to_owned().into(),
        provider: provider.to_owned().into(),
        label: SharedString::default(),
    })
}

async fn forget(note: OverlayNote, cx: &mut AsyncApp) -> Result<()> {
    let forgotten = cx.update(|cx| {
        // The agent may not have been told yet.
        if let Some((conversations, session)) = session_conversations(cx).zip(session_of(&note)) {
            conversations.withdraw_reject_reason(&session, note.id, cx);
        }
        agent_changes(cx).map(|tracker| tracker.read(cx).forget_note(note.id, cx))
    });
    forgotten
        .context("the review of agent changes is turned off")?
        .await
}

impl CodeGraph {
    pub(crate) fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&ui_text::text!("Find a symbol"), window, cx);
            editor
        });
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            cx.subscribe_in(
                &search,
                window,
                |this, _, event: &EditorEvent, window, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        this.search(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &project.read(cx).lsp_store(),
                window,
                |this, _, event, window, cx| match event {
                    LspStoreEvent::LanguageServerAdded(..)
                    | LspStoreEvent::LanguageServerRemoved(..) => this.refresh_later(window, cx),
                    LspStoreEvent::LanguageServerUpdate {
                        message: proto::update_language_server::Variant::WorkEnd(_),
                        ..
                    } => this.server_finished_work(window, cx),
                    _ => {}
                },
            ),
            // Notes are written while another tab is in front.
            cx.on_focus_in(&focus_handle, window, |this, _, cx| this.read_notes(cx)),
        ];
        Self {
            workspace,
            project,
            focus_handle,
            focus: FocusState::Nothing,
            structure: None,
            notes: NotesState::Loading,
            note_error: None,
            history: None,
            filters: Filters::default(),
            search,
            search_title: SharedString::default(),
            results: None,
            selected_result: 0,
            scroll: ScrollHandle::new(),
            viewport: Size::default(),
            center_pending: true,
            _lsp_handle: None,
            _buffer_events: None,
            focus_task: Task::ready(()),
            structure_task: Task::ready(()),
            last_read: LastRead::Unfinished { ready: false },
            notes_task: Task::ready(()),
            history_task: Task::ready(()),
            refresh_task: Task::ready(()),
            search_task: Task::ready(()),
            forgetting: HashMap::new(),
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn focused(&self) -> Option<&Focus> {
        match &self.focus {
            FocusState::Ready(focus) => Some(focus),
            _ => None,
        }
    }

    pub(crate) fn focus_cursor(
        &mut self,
        buffer: Entity<Buffer>,
        position: text::Anchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        self.find_focus(window, cx, async move |cx| {
            relations::focus_at_cursor(&project, &buffer, position, cx).await
        });
    }

    pub(crate) fn focus_target(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        self.find_focus(window, cx, async move |cx| {
            relations::focus_target(&project, target, cx).await
        });
        window.focus(&self.focus_handle, cx);
    }

    fn find_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        find: impl AsyncFnOnce(&mut AsyncApp) -> Result<Focus> + 'static,
    ) {
        self.results = None;
        self.focus = FocusState::Finding;
        self.structure = None;
        self.history = None;
        self.notes = NotesState::Loading;
        self.note_error = None;
        self.structure_task = Task::ready(());
        self.history_task = Task::ready(());
        self.refresh_task = Task::ready(());
        self.filters.expanded.clear();
        self.center_pending = true;
        self.focus_task = cx.spawn_in(window, async move |this, cx| {
            let found = find(cx).await;
            this.update_in(cx, |this, window, cx| match found {
                Ok(focus) => this.set_focus(focus, window, cx),
                Err(error) => {
                    this.focus = FocusState::Failed(format!("{error:#}").into());
                    cx.notify();
                }
            })
            .log_err();
        });
        cx.notify();
    }

    fn set_focus(&mut self, focus: Focus, window: &mut Window, cx: &mut Context<Self>) {
        let buffer = focus.buffer.clone();
        self._lsp_handle = Some(self.project.update(cx, |project, cx| {
            project.register_buffer_with_language_servers(&buffer, cx)
        }));
        self._buffer_events =
            Some(
                cx.subscribe_in(&buffer, window, |this, _, event, window, cx| {
                    if matches!(event, BufferEvent::Edited { .. }) {
                        this.refresh_later(window, cx);
                    }
                }),
            );
        self.search_title = focus.title();
        let title = self.search_title.clone();
        self.search
            .update(cx, |search, cx| search.set_text(title, window, cx));
        self.results = None;
        self.focus = FocusState::Ready(focus);
        self.read_structure(cx);
        self.read_history(cx);
        self.read_notes(cx);
        cx.notify();
    }

    fn server_finished_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(buffer) = self.focused().map(|focus| focus.buffer.clone()) else {
            return;
        };
        let was_ready = match self.last_read {
            LastRead::Unfinished { ready } => ready,
            LastRead::Finished { ready, at } => {
                ready && cx.background_executor().now().duration_since(at) < OWN_WORK
            }
        };
        let is_ready = matches!(
            relations::server_state(&self.project, &buffer, cx),
            ServerState::Ready(_)
        );
        if is_ready && !was_ready {
            self.refresh_later(window, cx);
        }
    }

    /// Reads the code again after it, or what the server knows about it, changed.
    fn refresh_later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self.focused().cloned() else {
            return;
        };
        let project = self.project.clone();
        self.refresh_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(REFRESH_DELAY).await;
            let symbols = match file_symbols(&project, &focus.buffer, &focus.abs_path, cx).await {
                Ok(symbols) => symbols,
                Err(error) => {
                    log::warn!("code graph: {error:#}");
                    return;
                }
            };
            this.update_in(cx, |this, _, cx| {
                let FocusState::Ready(current) = &mut this.focus else {
                    return;
                };
                if let Some(symbol) = &current.symbol {
                    let Some(found) = symbols.iter().find(|found| found.name == symbol.name) else {
                        this.focus = FocusState::Failed(ui_text::text!(
                            "{symbol} is no longer in {file}.",
                            symbol = display_name(symbol),
                            file = current.file_name()
                        ));
                        this.structure_task = Task::ready(());
                        cx.notify();
                        return;
                    };
                    current.symbol = Some(found.clone());
                }
                this.read_structure(cx);
                this.read_notes(cx);
            })
            .log_err();
        });
    }

    fn read_structure(&mut self, cx: &mut Context<Self>) {
        let Some(focus) = self.focused().cloned() else {
            return;
        };
        let project = self.project.clone();
        let depth = self.filters.depth;
        let ready = matches!(
            relations::server_state(&project, &focus.buffer, cx),
            ServerState::Ready(_)
        );
        self.last_read = LastRead::Unfinished { ready };
        self.structure_task = cx.spawn(async move |this, cx| {
            let structure = read_structure(&project, &focus, depth, cx).await;
            this.update(cx, |this, cx| {
                this.last_read = LastRead::Finished {
                    ready,
                    at: cx.background_executor().now(),
                };
                this.structure = Some(structure);
                cx.notify();
            })
            .log_err();
        });
    }

    fn read_history(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.focused().map(|focus| focus.path.clone()) else {
            return;
        };
        let project = self.project.clone();
        self.history_task = cx.spawn(async move |this, cx| {
            let history = read_history(&project, &path, cx).await;
            this.update(cx, |this, cx| {
                this.history = Some(history);
                cx.notify();
            })
            .log_err();
        });
    }

    fn read_notes(&mut self, cx: &mut Context<Self>) {
        let Some(focus) = self.focused().cloned() else {
            return;
        };
        let Some(tracker) = agent_changes(cx) else {
            self.notes = NotesState::Unavailable;
            return;
        };
        let project = self.project.clone();
        let reading = tracker.read(cx).notes_for_project(&focus.project_root, cx);
        self.notes_task = cx.spawn(async move |this, cx| {
            let notes = match reading.await {
                Ok(notes) => notes,
                Err(error) => {
                    log::warn!("code graph: reading notes: {error:#}");
                    this.update(cx, |this, cx| {
                        this.notes = NotesState::Unavailable;
                        cx.notify();
                    })
                    .log_err();
                    return;
                }
            };
            let symbols = file_symbols(&project, &focus.buffer, &focus.abs_path, cx)
                .await
                .log_err();
            let own_name = focus.note_symbol();
            let file = focus.path.path.as_unix_str().to_owned();
            let total = notes.len();
            let (here, others): (Vec<_>, Vec<_>) = notes
                .into_iter()
                .filter(|note| note.abs_path == focus.abs_path)
                .partition(|note| note.symbol_path == own_name);
            let orphaned = others
                .into_iter()
                .filter(|note| {
                    note.symbol_path != file
                        && symbols.as_ref().is_some_and(|symbols| {
                            !symbols.iter().any(|symbol| symbol.name == note.symbol_path)
                        })
                })
                .map(|note| OverlayNote {
                    stale: true,
                    ..note
                })
                .collect();
            this.update(cx, |this, cx| {
                this.notes = NotesState::Read(Notes {
                    project: total,
                    here,
                    orphaned,
                });
                cx.notify();
            })
            .log_err();
        });
    }

    pub(crate) fn forget_note(&mut self, id: NoteId, cx: &mut Context<Self>) {
        let NotesState::Read(notes) = &self.notes else {
            return;
        };
        let Some(note) = notes
            .here
            .iter()
            .chain(&notes.orphaned)
            .find(|note| note.id == id)
            .cloned()
        else {
            return;
        };
        if self.forgetting.contains_key(&id) {
            return;
        }
        self.note_error = None;
        let task = cx.spawn(async move |this, cx| {
            let result = forget(note, cx).await;
            this.update(cx, |this, cx| {
                this.forgetting.remove(&id);
                if let Err(error) = result {
                    log::error!("could not forget a note: {error:#}");
                    this.note_error = Some(ui_text::text!(
                        "Moon couldn't forget this note: {error}",
                        error = format!("{error:#}")
                    ));
                }
                this.read_notes(cx);
                cx.notify();
            })
            .log_err();
        });
        self.forgetting.insert(id, task);
    }

    /// Everything known so far, in the order it is drawn.
    pub(crate) fn edges(&self) -> Vec<Edge> {
        let mut edges = self
            .structure
            .as_ref()
            .map(|structure| structure.edges.clone())
            .unwrap_or_default();
        if let Some(History::Read { together, .. }) = &self.history
            && let Some(focus) = self.focused()
        {
            edges.extend(together.iter().map(|changed| {
                Edge::near(
                    Group::ChangesWith,
                    relations::file_node(changed.path.clone(), focus),
                )
            }));
        }
        if let NotesState::Read(notes) = &self.notes
            && let [first, others @ ..] = notes.here.as_slice()
        {
            let label = match (others, first.turn_no) {
                ([], Some(turn)) => ui_text::text!("1 note · turn {turn}", turn = turn),
                ([], None) => ui_text::text!("1 note"),
                (others, _) => ui_text::text!("{count} notes", count = others.len() + 1),
            };
            edges.push(Edge::near(
                Group::RejectNotes,
                Node {
                    label,
                    kind: None,
                    target: None,
                },
            ));
        }
        edges
    }

    pub(crate) fn toggle_layer(&mut self, layer: Layer, cx: &mut Context<Self>) {
        if !self.filters.hidden_layers.remove(&layer) {
            self.filters.hidden_layers.insert(layer);
        }
        cx.notify();
    }

    pub(crate) fn toggle_relation(&mut self, relation: Relation, cx: &mut Context<Self>) {
        if !self.filters.hidden_relations.remove(&relation) {
            self.filters.hidden_relations.insert(relation);
        }
        cx.notify();
    }

    pub(crate) fn expand(&mut self, group: Group, cx: &mut Context<Self>) {
        self.filters.expanded.insert(group);
        self.center_pending = true;
        cx.notify();
    }

    pub(crate) fn set_depth(&mut self, depth: u32, cx: &mut Context<Self>) {
        let before = self.filters.depth;
        self.filters.set_depth(depth);
        if self.filters.depth != before {
            self.center_pending = true;
            self.read_structure(cx);
            cx.notify();
        }
    }

    pub(crate) fn increase_depth(
        &mut self,
        _: &IncreaseDepth,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_depth(self.filters.depth + 1, cx);
    }

    pub(crate) fn decrease_depth(
        &mut self,
        _: &DecreaseDepth,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_depth(self.filters.depth.saturating_sub(1), cx);
    }

    pub(crate) fn find_symbol(
        &mut self,
        _: &FindSymbol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search.update(cx, |search, cx| {
            search.select_all(&editor::actions::SelectAll, window, cx);
        });
        window.focus(&self.search.focus_handle(cx), cx);
    }

    pub(crate) fn searching(&self, window: &Window, cx: &App) -> bool {
        self.search.focus_handle(cx).is_focused(window)
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.search.read(cx).text(cx).trim().to_owned();
        self.selected_result = 0;
        if query.is_empty() || query == self.search_title.as_ref() {
            self.results = None;
            self.search_task = Task::ready(());
            cx.notify();
            return;
        }
        let project = self.project.clone();
        let focus = self.focused().cloned();
        self.search_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            let hits = find_symbols(&project, focus, &query, cx).await;
            this.update(cx, |this, cx| {
                this.results = Some(hits);
                cx.notify();
            })
            .log_err();
        });
    }

    pub(crate) fn select_result(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.results.as_ref().map_or(0, Vec::len);
        if count > 0 {
            self.selected_result = if forward {
                (self.selected_result + 1) % count
            } else {
                (self.selected_result + count - 1) % count
            };
            cx.notify();
        }
    }

    pub(crate) fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_handle.is_focused(window) {
            self.open_definition(window, cx);
            return;
        }
        // Enter on a button or a node inside the tab is a click.
        if !self.searching(window, cx) {
            cx.propagate();
            return;
        }
        let hit = self
            .results
            .as_ref()
            .and_then(|results| results.get(self.selected_result))
            .cloned();
        if let Some(hit) = hit {
            self.focus_target(hit.target, window, cx);
        }
    }

    pub(crate) fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.searching(window, cx) {
            cx.propagate();
            return;
        }
        let title = self.search_title.clone();
        self.search
            .update(cx, |search, cx| search.set_text(title, window, cx));
        self.results = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn open_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self.focused() else {
            return;
        };
        let path = focus.path.clone();
        let position = focus.symbol.as_ref().map(|symbol| symbol.position);
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        window.defer(cx, move |window, cx| {
            let opening = workspace.update(cx, |workspace, cx| {
                workspace.open_path(path, None, true, window, cx)
            });
            window
                .spawn(cx, async move |cx| {
                    let item = opening.await?;
                    if let Some((editor, position)) = item.downcast::<Editor>().zip(position) {
                        editor.update_in(cx, |editor, window, cx| {
                            editor.go_to_singleton_buffer_point(position, window, cx);
                        })?;
                    }
                    anyhow::Ok(())
                })
                .detach_and_log_err(cx);
        });
    }

    /// The agent a question goes to, or `None` while there is none to ask.
    pub(crate) fn agent_name(&self, cx: &App) -> Option<SharedString> {
        if !moon_actions::agent::menu_available(cx) {
            return None;
        }
        let agent = agent_spi::session_directory(cx)?
            .read(cx)
            .0
            .default_agent(cx)?;
        Some(agent_spi::agent_registry(cx).display_name(&agent))
    }

    /// Starts a chat with the symbol attached. The person still writes the question.
    pub(crate) fn ask_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self.focused() else {
            return;
        };
        let (start_line, end_line, source) = match &focus.symbol {
            Some(symbol) => {
                let snapshot = focus.buffer.read(cx).snapshot();
                let end = Point::new(symbol.end_line, 0).min(snapshot.max_point());
                let source: String = snapshot
                    .text_for_range(Point::new(symbol.start_line - 1, 0).min(end)..end)
                    .collect();
                let source = source.trim_end().to_owned();
                (symbol.start_line, symbol.end_line, source)
            }
            None => (0, 0, String::new()),
        };
        let ask = AskFromMenu::Symbol {
            display_path: focus.path.path.as_unix_str().to_owned(),
            path: focus.abs_path.clone(),
            start_line,
            end_line,
            source: if source.len() > MAX_ASKED_BYTES {
                String::new()
            } else {
                source
            },
        };
        window.dispatch_action(Box::new(ask), cx);
    }

    /// Whether the agent is given a note, for the line under it.
    pub(crate) fn notes_are_sent(&self, cx: &App) -> bool {
        let model = |content: &agent_pieces::NativeAgentSettingsContent| {
            content.model_or_default(|name| std::env::var(name).ok())
        };
        agent_pieces::NativeAgentSettingsContent::get(cx).is_some_and(|content| {
            let model = model(content);
            [agent_pieces::REJECT_NOTES, agent_pieces::READ_SYMBOL]
                .into_iter()
                .all(|piece| {
                    content
                        .piece_choices()
                        .and_then(|choices| {
                            agent_pieces::piece_choice(choices, &model, &piece.into())
                        })
                        .unwrap_or(false)
                })
        })
    }

    pub(crate) fn rejected(note: &OverlayNote) -> bool {
        note.kind == NoteKind::RejectReason
    }
}

/// The focused file first, because its outline needs no server, then what the servers find.
async fn find_symbols(
    project: &Entity<Project>,
    focus: Option<Focus>,
    query: &str,
    cx: &mut AsyncApp,
) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let lowercase = query.to_lowercase();
    if let Some(focus) = focus {
        let symbols = file_symbols(project, &focus.buffer, &focus.abs_path, cx)
            .await
            .log_err()
            .unwrap_or_default();
        hits.extend(
            symbols
                .iter()
                .filter(|symbol| {
                    symbol.kind != Some("impl")
                        && display_name(symbol).to_lowercase().contains(&lowercase)
                })
                .map(|symbol| SearchHit {
                    label: display_name(symbol),
                    detail: focus.file_name(),
                    target: Target {
                        path: focus.path.clone(),
                        position: Some(symbol.position),
                    },
                }),
        );
    }
    let found = project
        .update(cx, |project, cx| project.symbols(query, cx))
        .await
        .log_err()
        .unwrap_or_default();
    for symbol in found {
        if hits.len() >= MAX_RESULTS {
            break;
        }
        let SymbolLocation::InProject(path) = symbol.path else {
            continue;
        };
        let position = symbol.range.start.0;
        let target = Target {
            path,
            position: Some(Point::new(position.row, position.column)),
        };
        let known = hits.iter().any(|hit| {
            hit.target.path == target.path
                && hit.target.position.map(|point| point.row) == Some(position.row)
        });
        if !known {
            hits.push(SearchHit {
                label: symbol.name.into(),
                detail: relations::file_name(&target.path),
                target,
            });
        }
    }
    hits.truncate(MAX_RESULTS);
    hits
}

pub(crate) fn server_is_ready(structure: &Structure) -> bool {
    matches!(
        structure.server,
        ServerState::Ready(_) | ServerState::Working(_)
    )
}

impl EventEmitter<()> for CodeGraph {}

impl Focusable for CodeGraph {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for CodeGraph {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        ui_text::text!("Code graph")
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree))
    }
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &OpenCodeGraph, window, cx| {
        open(workspace, window, cx);
    });
}
