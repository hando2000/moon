mod find_bar;
mod model;
mod render;

use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};

use agent_harness::AgentProfileId;
use collections::HashMap;
use editor::{Editor, EditorEvent};
use gpui::{
    App, ClipboardItem, Context, DismissEvent, Entity, FocusHandle, Focusable, ListAlignment,
    ListState, Pixels, Point, PromptButton, PromptLevel, SharedString, Subscription, Task,
    WeakEntity, Window, px,
};
use project::Project;
use settings::Settings as _;
use time::OffsetDateTime;
use ui::{ContextMenu, ContextMenuEntry, prelude::*};
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

use crate::{
    AgentChatSettings, ChatPanel, ChatView,
    chats::{chat_roots, ensure_agent_trusted, open_chat_by_id, open_chat_ids},
    session::{AgentSession, AgentStore, SavedMessage},
};
use find_bar::FindBar;
use model::{ChatDetails, ChatHits, ChatSource, HistoryChat, ListEntry};

/// Wide enough for the list and a chat side by side.
const SPLIT_MIN: f32 = 640.;
const LIST_WIDTH: f32 = 288.;
const LIST_OVERDRAW: f32 = 400.;
/// Hits shown for each chat before "N more".
const MAX_HITS: usize = 5;
const SEARCH_DELAY: Duration = Duration::from_millis(80);
/// Moving through the list quickly loads only the chat it stops on.
const PREVIEW_DELAY: Duration = Duration::from_millis(120);
const REFRESH_AFTER_INDEXING: usize = 25;

struct ChatHistoryToast;

pub(crate) fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(panel) = workspace.panel::<ChatPanel>(cx) else {
        return;
    };
    let workspace_entity = cx.entity();
    // The history reads the workspace while it is built, which this update still holds.
    window.defer(cx, move |window, cx| {
        panel.update(cx, |panel, cx| panel.show_history(window, cx));
        workspace_entity.update(cx, |workspace, cx| {
            workspace.focus_panel::<ChatPanel>(window, cx);
        });
    });
}

pub(crate) fn toggle(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let shown = workspace
        .panel::<ChatPanel>(cx)
        .filter(|panel| panel.read(cx).history().is_some())
        .filter(|_| crate::chat_panel::panel_is_visible(workspace, cx));
    match shown {
        Some(panel) => {
            panel.update(cx, |panel, cx| panel.hide_history(cx));
            cx.defer_in(window, |workspace, window, cx| {
                if crate::chat_panel::panel_is_visible(workspace, cx) {
                    workspace.focus_panel::<ChatPanel>(window, cx);
                }
            });
        }
        None => open(workspace, window, cx),
    }
}

pub(crate) fn fork_chat(
    id: SharedString,
    store: Entity<AgentStore>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let trusted = workspace
        .update(cx, |workspace, cx| {
            ensure_agent_trusted(workspace, window, cx)
        })
        .log_err()
        .unwrap_or(false);
    if !trusted {
        return;
    }
    let forking = store.update(cx, |store, cx| store.fork_session(&id, false, cx));
    window
        .spawn(cx, async move |cx| {
            let session = forking.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                crate::chat_panel::show_chat_in_panel(workspace, session, store, window, cx)
            })
        })
        .detach_and_log_err(cx);
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Section(SharedString),
    Chat {
        index: usize,
        nested: bool,
    },
    /// A message of a chat that matches the search.
    Hit {
        index: usize,
        hit: usize,
    },
    MoreHits(usize),
    Saved(usize),
}

/// Survives the list being rebuilt, unlike a row number.
#[derive(Clone, Debug, PartialEq)]
enum RowKey {
    Chat(SharedString),
    Hit(SharedString, usize),
    Saved(String, usize),
}

/// What to show when a chat is opened from a match.
#[derive(Clone)]
enum Landing {
    End,
    Match { query: String, entry: usize },
    Saved { entry: usize, text: String },
}

struct Reading {
    id: SharedString,
    chat: Entity<ChatView>,
    find: Option<Entity<FindBar>>,
}

struct RenameField {
    id: SharedString,
    editor: Entity<Editor>,
    _subscription: Subscription,
}

struct RowMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
}

/// Every chat of the project, by day, with a search that looks inside them. Reading one starts
/// no agent.
pub(crate) struct ChatHistory {
    store: Entity<AgentStore>,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    panel_width: Rc<Cell<Option<Pixels>>>,
    search: Entity<Editor>,
    showing_saved: bool,
    agent: Option<AgentProfileId>,
    cli_chats: Vec<HistoryChat>,
    chats: Vec<HistoryChat>,
    saved: Vec<(SavedMessage, HistoryChat)>,
    details: HashMap<SharedString, Arc<ChatDetails>>,
    results: Option<HashMap<SharedString, ChatHits>>,
    rows: Vec<Row>,
    list: ListState,
    selected: Option<RowKey>,
    reading: Option<Reading>,
    renaming: Option<RenameField>,
    row_menu: Option<RowMenu>,
    indexing: bool,
    _index: Task<()>,
    _search: Task<()>,
    _open: Task<()>,
    _cli_chats: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ChatHistory {
    pub(crate) fn new(
        store: Entity<AgentStore>,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        panel_width: Rc<Cell<Option<Pixels>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&ui_text::text!("Search titles and messages"), window, cx);
            editor
        });
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event: &EditorEvent, _, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.run_search(true, cx);
                }
            }),
            cx.observe_in(&store, window, |this, _, _, cx| this.refresh(cx)),
        ];
        let mut this = Self {
            store,
            project,
            workspace,
            panel_width,
            search,
            showing_saved: false,
            agent: None,
            cli_chats: Vec::new(),
            chats: Vec::new(),
            saved: Vec::new(),
            details: HashMap::default(),
            results: None,
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(LIST_OVERDRAW)),
            selected: None,
            reading: None,
            renaming: None,
            row_menu: None,
            indexing: false,
            _index: Task::ready(()),
            _search: Task::ready(()),
            _open: Task::ready(()),
            _cli_chats: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.load_cli_chats(window, cx);
        this.refresh(cx);
        this
    }

    fn is_split(&self) -> bool {
        self.panel_width
            .get()
            .is_some_and(|width| width >= px(SPLIT_MIN))
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).text(cx).trim().to_string()
    }

    fn load_cli_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.read(cx).is_via_remote_server() {
            return;
        }
        let registry = agent_spi::agent_registry(cx);
        for root in chat_roots(&self.project, cx) {
            for kind in AgentChatSettings::get_global(cx).visible_agents(cx) {
                let listing = self.store.update(cx, |store, cx| {
                    store.external_sessions(&kind, root.clone(), cx)
                });
                let root = root.clone();
                let label = registry.display_name(&kind);
                self._cli_chats.push(cx.spawn_in(
                    window,
                    async move |this, cx| match listing.await {
                        Ok(sessions) => {
                            this.update(cx, |this, cx| {
                                this.cli_chats.extend(sessions.into_iter().map(|session| {
                                    HistoryChat::from_cli(kind.clone(), root.clone(), session)
                                }));
                                this.refresh(cx);
                            })
                            .log_err();
                        }
                        Err(error) => log::info!("{label} saved chats unavailable: {error:#}"),
                    },
                ));
            }
        }
    }

    /// Rebuilds the list from the store. Cheap enough for every change the store announces.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let roots = chat_roots(&self.project, cx);
        let store = self.store.read(cx);
        let mut chats: Vec<HistoryChat> = store
            .sessions_in(&roots, cx)
            .into_iter()
            .filter(|session| session.started)
            .map(HistoryChat::from_session)
            .collect();
        self.saved = store
            .saved_messages()
            .iter()
            .filter_map(|message| {
                let chat = chats.iter().find(|chat| chat.id == message.chat_id)?;
                Some((message.clone(), chat.clone()))
            })
            .collect();
        self.saved
            .sort_by_key(|(message, _)| std::cmp::Reverse(message.saved_at));
        let imported: collections::HashSet<&str> = store
            .sessions_metadata()
            .flat_map(|metadata| [&metadata.native_session_id, &metadata.fork_source])
            .flatten()
            .map(String::as_str)
            .collect();
        chats.extend(
            self.cli_chats
                .iter()
                .filter(|chat| {
                    chat.native_session_id
                        .as_deref()
                        .is_none_or(|id| !imported.contains(id))
                })
                .cloned(),
        );
        let deleted = self
            .reading
            .as_ref()
            .is_some_and(|reading| reading.chat.read(cx).session().read(cx).is_deleted());
        if deleted {
            self.reading = None;
        }
        self.chats = chats;
        self.run_search(false, cx);
        self.index_changed_chats(cx);
    }

    /// Reads the transcripts that are new or changed, newest first, a few at a time.
    fn index_changed_chats(&mut self, cx: &mut Context<Self>) {
        if self.indexing {
            return;
        }
        let mut changed: Vec<(SharedString, i64)> = self
            .chats
            .iter()
            .filter(|chat| !chat.is_cli() && chat.status != model::ChatStatus::Working)
            .filter(|chat| {
                self.details
                    .get(&chat.id)
                    .is_none_or(|details| details.updated_at != chat.updated_at)
            })
            .map(|chat| (chat.id.clone(), chat.updated_at))
            .collect();
        if changed.is_empty() {
            return;
        }
        changed.sort_by_key(|(_, updated_at)| std::cmp::Reverse(*updated_at));
        self.indexing = true;
        let store = self.store.clone();
        self._index = cx.spawn(async move |this, cx| {
            for batch in changed.chunks(REFRESH_AFTER_INDEXING) {
                let mut read = Vec::with_capacity(batch.len());
                for (id, updated_at) in batch.iter().cloned() {
                    let loading = store.update(cx, |store, cx| store.saved_transcript(&id, cx));
                    let details = cx
                        .background_spawn(async move {
                            anyhow::Ok(model::read_transcript(&loading.await?, updated_at))
                        })
                        .await;
                    // An unreadable chat still lists, and is not tried again until it changes.
                    let details = details.log_err().unwrap_or_else(|| ChatDetails {
                        updated_at,
                        ..ChatDetails::default()
                    });
                    read.push((id, Arc::new(details)));
                }
                let open = this.update(cx, |this, cx| {
                    this.details.extend(read);
                    this.run_search(false, cx);
                });
                if open.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                this.indexing = false;
                this.index_changed_chats(cx);
            })
            .log_err();
        });
    }

    fn run_search(&mut self, typed: bool, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if query.is_empty() {
            self._search = Task::ready(());
            self.results = None;
            if typed {
                self.selected = None;
            }
            self.rebuild_rows(cx);
            return;
        }
        let chats: Vec<_> = self
            .chats
            .iter()
            .map(|chat| {
                (
                    chat.id.clone(),
                    chat.title.clone(),
                    self.details.get(&chat.id).cloned(),
                )
            })
            .collect();
        self._search = cx.spawn(async move |this, cx| {
            if typed {
                cx.background_executor().timer(SEARCH_DELAY).await;
            }
            let found = cx
                .background_spawn(async move { model::search(&chats, &query) })
                .await;
            this.update(cx, |this, cx| {
                this.results = found.map(|found| {
                    found
                        .into_iter()
                        .map(|chat| (chat.id.clone(), chat))
                        .collect()
                });
                if typed {
                    this.selected = None;
                }
                this.rebuild_rows(cx);
            })
            .log_err();
        });
    }

    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let rows = if self.showing_saved {
            self.saved_rows(cx)
        } else {
            self.chat_rows()
        };
        if rows != self.rows {
            let scroll_top = self.list.logical_scroll_top();
            self.list.reset(rows.len());
            self.list.scroll_to(scroll_top);
            self.rows = rows;
        } else {
            self.list.remeasure();
        }
        if self.selected_row().is_none() {
            self.selected = None;
        }
        cx.notify();
    }

    fn saved_rows(&self, cx: &App) -> Vec<Row> {
        let query = self.query(cx).to_lowercase();
        self.saved
            .iter()
            .enumerate()
            .filter(|(_, (_, chat))| self.agent.as_ref().is_none_or(|agent| *agent == chat.kind))
            .filter(|(_, (message, chat))| {
                query.is_empty()
                    || message.text.to_lowercase().contains(&query)
                    || chat.title.to_lowercase().contains(&query)
            })
            .map(|(index, _)| Row::Saved(index))
            .collect()
    }

    fn chat_rows(&self) -> Vec<Row> {
        let listed = |chat: &HistoryChat| {
            self.agent.as_ref().is_none_or(|agent| *agent == chat.kind)
                && self
                    .results
                    .as_ref()
                    .is_none_or(|results| results.contains_key(&chat.id))
        };
        let now = now();
        let mut rows = Vec::new();
        if let Some(results) = &self.results {
            let mut found: Vec<usize> = (0..self.chats.len())
                .filter(|index| listed(&self.chats[*index]))
                .collect();
            found.sort_by_key(|index| std::cmp::Reverse(self.chats[*index].updated_at));
            for index in found {
                rows.push(Row::Chat {
                    index,
                    nested: false,
                });
                let hits = results
                    .get(&self.chats[index].id)
                    .map_or(0, |chat| chat.hits.len());
                rows.extend((0..hits.min(MAX_HITS)).map(|hit| Row::Hit { index, hit }));
                if hits > MAX_HITS {
                    rows.push(Row::MoreHits(hits - MAX_HITS));
                }
            }
            return rows;
        }
        let (positions, chats): (Vec<usize>, Vec<HistoryChat>) = self
            .chats
            .iter()
            .enumerate()
            .filter(|(_, chat)| listed(chat))
            .map(|(index, chat)| (index, chat.clone()))
            .unzip();
        rows.extend(
            model::arrange(&chats, now)
                .into_iter()
                .map(|entry| match entry {
                    ListEntry::Section(section) => Row::Section(section.label(now)),
                    ListEntry::Chat { index, nested } => Row::Chat {
                        index: positions[index],
                        nested,
                    },
                }),
        );
        rows
    }

    fn key(&self, row: &Row) -> Option<RowKey> {
        match row {
            Row::Section(_) | Row::MoreHits(_) => None,
            Row::Chat { index, .. } => Some(RowKey::Chat(self.chats.get(*index)?.id.clone())),
            Row::Hit { index, hit } => Some(RowKey::Hit(self.chats.get(*index)?.id.clone(), *hit)),
            Row::Saved(index) => {
                let (message, _) = self.saved.get(*index)?;
                Some(RowKey::Saved(message.chat_id.clone(), message.entry))
            }
        }
    }

    fn selected_row(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows
            .iter()
            .position(|row| self.key(row).as_ref() == Some(selected))
    }

    fn select_step(&mut self, step: isize, cx: &mut Context<Self>) {
        let selectable: Vec<(usize, RowKey)> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| Some((index, self.key(row)?)))
            .collect();
        let last = selectable.len() as isize - 1;
        if last < 0 {
            return;
        }
        let current = self
            .selected_row()
            .and_then(|row| selectable.iter().position(|(index, _)| *index == row));
        let next = match current {
            Some(current) => (current as isize + step).clamp(0, last),
            None if step > 0 => 0,
            None => last,
        };
        let Some((row, key)) = selectable.into_iter().nth(next as usize) else {
            return;
        };
        self.selected = Some(key);
        // The section label above the first chat comes along.
        self.list.scroll_to_reveal_item(row.saturating_sub(1));
        self.list.scroll_to_reveal_item(row);
        cx.notify();
    }

    /// Side by side there is always a chat to read, so the first one opens by itself.
    fn select_first_when_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let nothing_picked =
            |this: &Self| this.selected.is_none() && this.is_split() && !this.showing_saved;
        if nothing_picked(self) && !self.rows.is_empty() {
            cx.defer_in(window, move |this, window, cx| {
                if nothing_picked(this) {
                    this.move_selection(1, window, cx);
                }
            });
        }
    }

    fn move_selection(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.select_step(step, cx);
        self.preview_selected(window, cx);
    }

    /// Side by side, moving through the list shows each chat. A CLI chat waits to be opened,
    /// because opening it brings it into Moon.
    fn preview_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_split() {
            return;
        }
        let Some((id, landing)) = self.selected_target(cx) else {
            return;
        };
        if self.chat(&id).is_none_or(HistoryChat::is_cli) {
            self.reading = None;
            cx.notify();
            return;
        }
        self.read(id, landing, Some(PREVIEW_DELAY), false, window, cx);
    }

    fn chat(&self, id: &str) -> Option<&HistoryChat> {
        self.chats.iter().find(|chat| chat.id.as_ref() == id)
    }

    fn selected_target(&self, cx: &App) -> Option<(SharedString, Landing)> {
        Some(match self.selected.clone()? {
            RowKey::Chat(id) => {
                let first_hit = self
                    .results
                    .as_ref()
                    .and_then(|results| results.get(&id)?.hits.first());
                let landing = first_hit.map_or(Landing::End, |hit| Landing::Match {
                    query: self.query(cx),
                    entry: hit.entry,
                });
                (id, landing)
            }
            RowKey::Hit(id, hit) => {
                let entry = self.results.as_ref()?.get(&id)?.hits.get(hit)?.entry;
                let query = self.query(cx);
                (id, Landing::Match { query, entry })
            }
            RowKey::Saved(chat_id, entry) => {
                let (message, _) = self
                    .saved
                    .iter()
                    .find(|(message, _)| message.chat_id == chat_id && message.entry == entry)?;
                let text = message.text.clone();
                (chat_id.into(), Landing::Saved { entry, text })
            }
        })
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, landing)) = self.selected_target(cx) else {
            return;
        };
        let already_open = matches!(landing, Landing::End)
            && self.workspace.upgrade().is_some_and(|workspace| {
                open_chat_ids(workspace.read(cx), cx).contains(id.as_ref())
            });
        if already_open {
            self.open_in_tab(id, window, cx);
        } else {
            self.read(id, landing, None, true, window, cx);
        }
    }

    /// Loads a chat, or brings a CLI chat into Moon.
    fn load(&self, id: &str, cx: &mut Context<Self>) -> Task<anyhow::Result<Entity<AgentSession>>> {
        let source = self
            .chat(id)
            .map(|chat| (chat.kind.clone(), chat.source.clone()));
        self.store.update(cx, |store, cx| match source {
            Some((kind, ChatSource::Cli { root, session })) => {
                store.continue_external(kind, root, session, cx)
            }
            _ => store.open_session(id, cx),
        })
    }

    fn read(
        &mut self,
        id: SharedString,
        landing: Landing,
        delay: Option<Duration>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .reading
            .as_ref()
            .is_some_and(|reading| reading.id == id)
        {
            self._open = Task::ready(());
            self.land(landing, focus, window, cx);
            return;
        }
        self._open = cx.spawn_in(window, async move |this, cx| {
            if let Some(delay) = delay {
                cx.background_executor().timer(delay).await;
            }
            let Some(loading) = this.update(cx, |this, cx| this.load(&id, cx)).log_err() else {
                return;
            };
            let loaded = loading.await;
            this.update_in(cx, |this, window, cx| match loaded {
                Ok(session) => {
                    // A chat brought in from a CLI has a new id from here on.
                    let id: SharedString = session.read(cx).metadata().id.clone().into();
                    if this.selected.is_none() || this.chat(&id).is_none() {
                        this.selected = Some(RowKey::Chat(id.clone()));
                    }
                    let (store, project) = (this.store.clone(), this.project.clone());
                    let workspace = this.workspace.clone();
                    let chat = cx.new(|cx| {
                        ChatView::new(session, store, project, workspace, window, cx).reading()
                    });
                    this.reading = Some(Reading {
                        id,
                        chat,
                        find: None,
                    });
                    this.land(landing, focus, window, cx);
                }
                Err(error) => this.show_toast(
                    ui_text::text!(
                        "Couldn't open the chat: {error}",
                        error = format!("{error:#}")
                    ),
                    cx,
                ),
            })
            .log_err();
        });
    }

    fn show_toast(&self, message: SharedString, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.show_toast(
                    Toast::new(
                        NotificationId::unique::<ChatHistoryToast>(),
                        message.to_string(),
                    )
                    .autohide(),
                    cx,
                )
            })
            .log_err();
    }

    fn land(&mut self, landing: Landing, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.reading.as_ref().map(|reading| reading.chat.clone()) else {
            return;
        };
        match landing {
            Landing::End => self.close_find_bar(window, cx),
            Landing::Match { query, entry } => {
                self.show_find_bar(query, Some(entry), window, cx);
            }
            Landing::Saved { entry, text } => {
                self.close_find_bar(window, cx);
                if !chat.update(cx, |chat, cx| chat.reveal_message(entry, &text, cx)) {
                    self.show_toast(ui_text::text!("This message is no longer in its chat."), cx);
                }
            }
        }
        if focus {
            window.focus(&chat.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn show_find_bar(
        &mut self,
        query: String,
        entry: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reading) = &mut self.reading else {
            return;
        };
        match &reading.find {
            Some(find) => find.update(cx, |find, cx| find.search_for(query, entry, window, cx)),
            None => {
                let chat = reading.chat.clone();
                let find = cx.new(|cx| FindBar::new(chat, query, entry, window, cx));
                cx.subscribe_in(&find, window, |this, _, _: &DismissEvent, window, cx| {
                    this.close_find_bar(window, cx);
                    if let Some(reading) = &this.reading {
                        window.focus(&reading.chat.focus_handle(cx), cx);
                    }
                })
                .detach();
                reading.find = Some(find);
            }
        }
        cx.notify();
    }

    fn close_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let find = self
            .reading
            .as_mut()
            .and_then(|reading| reading.find.take());
        if let Some(find) = find {
            find.update(cx, |find, cx| find.clear(window, cx));
            cx.notify();
        }
    }

    fn open_in_tab(&mut self, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat(&id).is_some_and(HistoryChat::is_cli) {
            let loading = self.load(&id, cx);
            let (store, workspace) = (self.store.clone(), self.workspace.clone());
            cx.spawn_in(window, async move |_, cx| {
                let session = loading.await?;
                workspace.update_in(cx, |workspace, window, cx| {
                    crate::chat_panel::show_chat_in_panel(workspace, session, store, window, cx)
                })
            })
            .detach_and_log_err(cx);
            return;
        }
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    open_chat_by_id(workspace, id.to_string(), window, cx)
                })
                .log_err();
        });
    }

    /// Escape steps back: out of the chat, then out of the search, then out of the history.
    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reading.is_some() && !self.is_split() {
            self.reading = None;
            self._open = Task::ready(());
            window.focus(&self.search.focus_handle(cx), cx);
            cx.notify();
        } else if !self.query(cx).is_empty() {
            self.search
                .update(cx, |search, cx| search.set_text("", window, cx));
        } else {
            self.leave(window, cx);
        }
    }

    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    if workspace
                        .panel::<ChatPanel>(cx)
                        .is_some_and(|panel| panel.read(cx).history().is_some())
                    {
                        toggle(workspace, window, cx);
                    }
                })
                .log_err();
        });
    }

    fn start_rename(&mut self, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(title) = self.chat(&id).map(|chat| chat.title.clone()) else {
            return;
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(title, window, cx);
            editor.select_all(&editor::actions::SelectAll, window, cx);
            editor
        });
        window.focus(&editor.focus_handle(cx), cx);
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |this, _, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::Blurred) {
                    this.finish_rename(true, window, cx);
                }
            },
        );
        self.renaming = Some(RenameField {
            id,
            editor,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn finish_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.renaming.take() else {
            return;
        };
        let title = field.editor.read(cx).text(cx).trim().to_string();
        if save && !title.is_empty() {
            self.store
                .update(cx, |store, cx| store.rename_session(&field.id, title, cx));
        }
        window.focus(&self.search.focus_handle(cx), cx);
        cx.notify();
    }

    fn confirm_delete(&mut self, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(title) = self.chat(&id).map(|chat| chat.title.clone()) else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &ui_text::text!("Delete \"{title}\"?", title = title),
            Some(&ui_text::text!(
                "The chat and its history are removed from Moon. This can't be undone."
            )),
            &[
                PromptButton::new(ui_text::text!("Delete")),
                PromptButton::cancel(ui_text::text!("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update(cx, |this, cx| {
                this.store
                    .update(cx, |store, cx| store.delete_session(&id, cx));
            })
            .log_err();
        })
        .detach();
    }

    fn show_row_menu(
        &mut self,
        id: SharedString,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.chat(&id).cloned() else {
            return;
        };
        self.selected = Some(RowKey::Chat(id.clone()));
        self.preview_selected(window, cx);
        let history = cx.entity().downgrade();
        let focus_handle = self.search.focus_handle(cx);
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let entry = |action: fn(
                &mut ChatHistory,
                SharedString,
                &mut Window,
                &mut Context<ChatHistory>,
            )| {
                let (history, id) = (history.clone(), id.clone());
                move |window: &mut Window, cx: &mut App| {
                    history
                        .update(cx, |this, cx| action(this, id.clone(), window, cx))
                        .log_err();
                }
            };
            let menu = menu.context(focus_handle).entry(
                ui_text::text!("Open in New Tab"),
                Some(Box::new(menu::SecondaryConfirm)),
                entry(|this, id, window, cx| this.open_in_tab(id, window, cx)),
            );
            let menu = if chat.is_cli() {
                menu
            } else {
                menu.entry(
                    ui_text::text!("Fork Chat"),
                    None,
                    entry(|this, id, window, cx| {
                        let (store, workspace) = (this.store.clone(), this.workspace.clone());
                        window.defer(cx, move |window, cx| {
                            fork_chat(id, store, workspace, window, cx)
                        });
                    }),
                )
                .separator()
                .entry(
                    ui_text::text!("Rename"),
                    None,
                    entry(|this, id, window, cx| {
                        cx.defer_in(window, |this, window, cx| this.start_rename(id, window, cx));
                        this.row_menu = None;
                    }),
                )
                .entry(
                    if chat.pinned {
                        ui_text::text!("Unpin")
                    } else {
                        ui_text::text!("Pin")
                    },
                    None,
                    entry(|this, id, _, cx| {
                        let pinned = this.chat(&id).is_some_and(|chat| chat.pinned);
                        this.store
                            .update(cx, |store, cx| store.set_pinned(&id, !pinned, cx));
                    }),
                )
            };
            let menu = match chat.native_session_id.clone() {
                Some(native_id) => menu.entry(
                    ui_text::text!("Copy Agent Session ID"),
                    None,
                    move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(native_id.clone()))
                    },
                ),
                None => menu,
            };
            if chat.is_cli() {
                return menu;
            }
            menu.separator().item(
                ContextMenuEntry::new(ui_text::text!("Delete…"))
                    .destructive()
                    .handler(entry(|this, id, window, cx| {
                        // The closing menu would take the focus back from the question.
                        this.row_menu = None;
                        window.focus(&this.search.focus_handle(cx), cx);
                        cx.defer_in(window, |this, window, cx| {
                            this.confirm_delete(id, window, cx)
                        });
                    })),
            )
        });
        let dismiss = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.row_menu = None;
            if this.renaming.is_none() {
                window.focus(&this.search.focus_handle(cx), cx);
            }
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.row_menu = Some(RowMenu {
            menu,
            position,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    fn set_showing_saved(&mut self, showing_saved: bool, cx: &mut Context<Self>) {
        self.showing_saved = showing_saved;
        self.selected = None;
        self.rebuild_rows(cx);
    }

    fn set_agent(&mut self, agent: Option<AgentProfileId>, cx: &mut Context<Self>) {
        self.agent = agent;
        self.selected = None;
        self.rebuild_rows(cx);
    }

    fn set_all_projects(&mut self, all_projects: bool, cx: &mut Context<Self>) {
        self.selected = None;
        self.store.update(cx, |store, cx| {
            store.update_list_prefs(|prefs| prefs.all_projects = all_projects, cx)
        });
        self.refresh(cx);
    }
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

impl Focusable for ChatHistory {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.reading {
            Some(reading) if !self.is_split() => reading.chat.focus_handle(cx),
            _ => self.search.focus_handle(cx),
        }
    }
}

#[cfg(test)]
mod tests;
