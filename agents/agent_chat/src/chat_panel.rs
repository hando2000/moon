use crate::{
    AgentChatSettings, AgentProfileId, AskAgentAboutSelection, MoveChatToPanel, MoveChatToTab,
    ToggleChatPanel,
    chat_view::{ChatView, extract_editor_context},
    chats::{agent_chat_enabled, chat_view_for, create_session, empty_chat, store_for},
    history::ChatHistory,
    session::{AgentSession, AgentStore},
};
use anyhow::Result;
use db::kvp::KeyValueStore;
use editor::{Editor, EditorEvent};
use futures::{StreamExt as _, stream::FuturesUnordered};
use gpui::{
    Action, App, AsyncWindowContext, Context, Entity, EventEmitter, ExternalPaths, FocusHandle,
    Focusable, Global, IntoElement, KeyContext, ParentElement, Pixels, Render, Styled,
    Subscription, WeakEntity, Window, div, px,
};
use project::Project;
use serde::{Deserialize, Serialize};
use settings::{DockSide, Settings as _};
use std::{cell::Cell, rc::Rc, sync::Arc};
use ui::{
    Button, ButtonCommon as _, ButtonStyle, Color, ElevationIndex, Icon, IconName, IconSize,
    LabelSize, Tooltip, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    DraggedSelection, ItemHandle, Pane, Toast, ToolbarItemEvent, ToolbarItemLocation,
    ToolbarItemView, Workspace, WorkspaceId,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotificationId,
    pane::{self, DraggedTab},
};

const CHAT_PANEL_KEY: &str = "AgentChatPanel";
const OPENS_IN_PANEL_KEY: &str = "agent_chat_opens_in_panel";

struct OpensInPanel(bool);

impl Global for OpensInPanel {}

fn opens_in_panel(cx: &App) -> bool {
    cx.try_global::<OpensInPanel>()
        .is_some_and(|opens_in_panel| opens_in_panel.0)
}

fn remember_where_chats_open(in_panel: bool, cx: &mut App) {
    if opens_in_panel(cx) == in_panel {
        return;
    }
    cx.set_global(OpensInPanel(in_panel));
    let db = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        if in_panel {
            db.write_kvp(OPENS_IN_PANEL_KEY.into(), "1".into()).await
        } else {
            db.delete_kvp(OPENS_IN_PANEL_KEY.into()).await
        }
    });
}

pub(crate) fn visible_chat(workspace: &Workspace, cx: &App) -> Option<Entity<ChatView>> {
    if !panel_is_visible(workspace, cx) {
        return None;
    }
    workspace.panel::<ChatPanel>(cx)?.read(cx).active_chat(cx)
}

pub(crate) fn docked_chat_for(
    workspace: &Workspace,
    session: &Entity<AgentSession>,
    cx: &App,
) -> Option<Entity<ChatView>> {
    let panel = workspace.panel::<ChatPanel>(cx)?;
    chat_in_pane(&panel.read(cx).pane, session, cx)
}

fn chat_in_pane(
    pane: &Entity<Pane>,
    session: &Entity<AgentSession>,
    cx: &App,
) -> Option<Entity<ChatView>> {
    pane.read(cx)
        .items_of_type::<ChatView>()
        .find(|view| view.read(cx).session() == session)
}

pub(crate) fn should_open_in_panel(workspace: &Workspace, cx: &App) -> bool {
    opens_in_panel(cx) && workspace.panel::<ChatPanel>(cx).is_some()
}

pub fn init(cx: &mut App) {
    crate::inline_ask::init(cx);
    let saved = KeyValueStore::global(cx)
        .read_kvp(OPENS_IN_PANEL_KEY)
        .log_err()
        .flatten()
        .is_some();
    cx.set_global(OpensInPanel(saved));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace
            .register_action(|workspace, _: &ToggleChatPanel, window, cx| {
                let has_content = workspace
                    .panel::<ChatPanel>(cx)
                    .is_some_and(|panel| panel.read(cx).has_content(cx));
                if agent_chat_enabled(cx) && (has_content || panel_is_visible(workspace, cx)) {
                    workspace.toggle_panel_focus::<ChatPanel>(window, cx);
                }
            })
            .register_action(|workspace, _: &MoveChatToPanel, window, cx| {
                let active_chat = workspace
                    .active_item(cx)
                    .and_then(|item| item.downcast::<ChatView>())
                    .filter(|view| !view.read(cx).is_subagent());
                if let Some(view) = active_chat {
                    move_chat_to_panel(workspace, view, window, cx);
                }
            })
            .register_action(|workspace, _: &MoveChatToTab, window, cx| {
                let active_chat = workspace
                    .panel::<ChatPanel>(cx)
                    .and_then(|panel| panel.read(cx).active_chat(cx));
                if let Some(view) = active_chat {
                    move_chat_to_tab(workspace, view, window, cx);
                }
            })
            .register_action(|workspace, _: &AskAgentAboutSelection, window, cx| {
                if agent_chat_enabled(cx) {
                    ask_agent_about_selection(workspace, window, cx);
                }
            });
    })
    .detach();
}

pub(crate) fn panel_is_visible(workspace: &Workspace, cx: &App) -> bool {
    workspace.all_docks().iter().any(|dock| {
        dock.read(cx)
            .visible_panel()
            .is_some_and(|panel| panel.panel_key() == CHAT_PANEL_KEY)
    })
}

pub(crate) fn show_chat_in_panel(
    workspace: &mut Workspace,
    session: Entity<AgentSession>,
    store: Entity<AgentStore>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let view = match crate::chats::chat_view_for(workspace, &session, cx) {
        Some(view) => view,
        None => {
            let project = workspace.project().clone();
            let weak_workspace = cx.entity().downgrade();
            cx.new(|cx| ChatView::new(session, store, project, weak_workspace, window, cx))
        }
    };
    move_chat_to_panel(workspace, view, window, cx);
}

pub(crate) fn move_chat_to_panel(
    workspace: &mut Workspace,
    view: Entity<ChatView>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !agent_chat_enabled(cx) || view.read(cx).is_subagent() {
        return;
    }
    let Some(panel) = workspace.panel::<ChatPanel>(cx) else {
        return;
    };
    remember_where_chats_open(true, cx);
    for pane in workspace.panes().to_vec() {
        pane.update(cx, |pane, cx| {
            if pane.index_for_item(&view).is_some() {
                pane.remove_item(view.entity_id(), false, true, window, cx);
            }
        });
    }
    let pane = panel.read(cx).pane.clone();
    pane.update(cx, |pane, cx| {
        pane.add_item(Box::new(view), true, false, None, window, cx)
    });
    panel.update(cx, |panel, cx| panel.hide_history(cx));
    cx.defer_in(window, |workspace, window, cx| {
        workspace.focus_panel::<ChatPanel>(window, cx);
    });
}

/// Gives a chat that was being read in the history its place among the open ones.
pub(crate) fn keep_chat(
    workspace: &mut Workspace,
    view: Entity<ChatView>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let session = view.read(cx).session().clone();
    match crate::chats::chat_view_for(workspace, &session, cx) {
        Some(open) if open.read(cx).is_docked() => reveal_chat(workspace, &open, window, cx),
        Some(open) => {
            if let Some(panel) = workspace.panel::<ChatPanel>(cx) {
                panel.update(cx, |panel, cx| panel.hide_history(cx));
            }
            workspace.activate_item(&open, true, true, window, cx);
        }
        None => move_chat_to_panel(workspace, view, window, cx),
    }
}

pub(crate) fn reveal_chat(
    workspace: &mut Workspace,
    view: &Entity<ChatView>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(panel) = workspace.panel::<ChatPanel>(cx) else {
        return;
    };
    panel.read(cx).pane.clone().update(cx, |pane, cx| {
        if let Some(index) = pane.index_for_item(view) {
            pane.activate_item(index, true, false, window, cx);
        }
    });
    panel.update(cx, |panel, cx| panel.hide_history(cx));
    cx.defer_in(window, |workspace, window, cx| {
        workspace.focus_panel::<ChatPanel>(window, cx);
    });
}

pub(crate) fn move_chat_to_tab(
    workspace: &mut Workspace,
    view: Entity<ChatView>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(panel) = workspace.panel::<ChatPanel>(cx) else {
        return;
    };
    let pane = panel.read(cx).pane.clone();
    if pane.read(cx).index_for_item(&view).is_none() {
        return;
    }
    remember_where_chats_open(false, cx);
    pane.update(cx, |pane, cx| {
        pane.remove_item(view.entity_id(), false, false, window, cx)
    });
    view.update(cx, |view, cx| view.set_docked(false, window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

pub(crate) fn open_new_chat_in_panel(
    workspace: &mut Workspace,
    kind: AgentProfileId,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Entity<ChatView>> {
    let empty =
        empty_chat(workspace, &kind, cx).and_then(|session| chat_view_for(workspace, &session, cx));
    if let Some(empty) = empty {
        move_chat_to_panel(workspace, empty.clone(), window, cx);
        return Some(empty);
    }
    let session = create_session(workspace, kind.clone(), window, cx)?;
    let store = store_for(workspace, cx);
    store.update(cx, |store, cx| store.update_agent_if_due(&kind, cx));
    let project = workspace.project().clone();
    let weak_workspace = cx.entity().downgrade();
    let view = cx.new(|cx| ChatView::new(session, store, project, weak_workspace, window, cx));
    move_chat_to_panel(workspace, view.clone(), window, cx);
    Some(view)
}

pub(crate) fn ask_agent_about_selection(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !agent_chat_enabled(cx) || !crate::chats::ensure_agent_trusted(workspace, window, cx) {
        return;
    }
    let Some(editor) = workspace
        .active_item(cx)
        .and_then(|item| item.downcast::<Editor>())
    else {
        return;
    };
    let Some(snippet) = extract_editor_context(&editor, cx) else {
        return;
    };
    let active_chat = workspace
        .panel::<ChatPanel>(cx)
        .and_then(|panel| panel.read(cx).active_chat(cx));
    let chat = match active_chat {
        Some(chat) => {
            chat.update(cx, |chat, cx| chat.attach_context(snippet, window, cx));
            reveal_chat(workspace, &chat, window, cx);
            chat
        }
        None => {
            let Some(kind) = AgentChatSettings::get_global(cx)
                .visible_agents(cx)
                .into_iter()
                .next()
            else {
                workspace.show_toast(
                    Toast::new(
                        NotificationId::unique::<ChatPanel>(),
                        ui_text::text!("No agent providers are enabled.").to_string(),
                    )
                    .autohide(),
                    cx,
                );
                return;
            };
            let Some(chat) = open_new_chat_in_panel(workspace, kind, window, cx) else {
                return;
            };
            chat.update(cx, |chat, cx| chat.attach_context(snippet, window, cx));
            chat
        }
    };
    let composer_focus = chat.read(cx).composer_focus_handle(cx);
    cx.defer_in(window, move |workspace, window, cx| {
        workspace.focus_panel::<ChatPanel>(window, cx);
        window.focus(&composer_focus, cx);
    });
}

fn editor_is_askable(editor: &Entity<Editor>, cx: &App) -> bool {
    editor
        .read(cx)
        .buffer()
        .read(cx)
        .as_singleton()
        .is_some_and(|buffer| {
            let buffer = buffer.read(cx);
            buffer.file().is_some() || !buffer.is_empty()
        })
}

pub(crate) struct AskAgentToolbarItem {
    workspace: WeakEntity<Workspace>,
    editor: Option<WeakEntity<Editor>>,
    subscription: Option<Subscription>,
    has_target: bool,
}

impl AskAgentToolbarItem {
    pub(crate) fn new(workspace: WeakEntity<Workspace>) -> Self {
        Self {
            workspace,
            editor: None,
            subscription: None,
            has_target: false,
        }
    }

    fn current_location(&self, cx: &App) -> ToolbarItemLocation {
        if self.has_target && agent_chat_enabled(cx) {
            ToolbarItemLocation::PrimaryRight
        } else {
            ToolbarItemLocation::Hidden
        }
    }
}

impl EventEmitter<ToolbarItemEvent> for AskAgentToolbarItem {}

impl ToolbarItemView for AskAgentToolbarItem {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolbarItemLocation {
        self.editor = None;
        self.subscription = None;
        self.has_target = false;
        if !agent_chat_enabled(cx) {
            cx.notify();
            return ToolbarItemLocation::Hidden;
        }
        if let Some(editor) = active_pane_item.and_then(|item| item.downcast::<Editor>()) {
            self.has_target = editor_is_askable(&editor, cx);
            self.editor = Some(editor.downgrade());
            self.subscription = Some(cx.subscribe(
                &editor,
                |this, editor, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::BufferEdited | EditorEvent::Saved) {
                        let next = editor_is_askable(&editor, cx);
                        if next != this.has_target {
                            this.has_target = next;
                            cx.emit(ToolbarItemEvent::ChangeLocation(this.current_location(cx)));
                            cx.notify();
                        }
                    }
                },
            ));
        }
        cx.notify();
        self.current_location(cx)
    }
}

impl Render for AskAgentToolbarItem {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.has_target || !agent_chat_enabled(cx) {
            return div().into_any_element();
        }
        let narrow = window.viewport_size().width < px(1100.);
        let label = if narrow {
            ui_text::text!("Ask agent")
        } else {
            ui_text::text!("Ask an agent about this")
        };
        let workspace = self.workspace.clone();
        h_flex()
            .items_center()
            .px_1()
            .child(
                Button::new("ask-agent-about-selection", label)
                    .style(ButtonStyle::Outlined)
                    .layer(ElevationIndex::ElevatedSurface)
                    .label_size(LabelSize::Small)
                    .start_icon(
                        Icon::new(IconName::Sparkle)
                            .size(IconSize::XSmall)
                            .color(Color::Accent),
                    )
                    .tooltip(Tooltip::for_action_title(
                        ui_text::text!("Ask an agent about this"),
                        &AskAgentAboutSelection,
                    ))
                    .on_click(move |_, window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                ask_agent_about_selection(workspace, window, cx)
                            })
                            .log_err();
                    }),
            )
            .into_any_element()
    }
}

fn saved_chats_key(workspace_id: WorkspaceId) -> String {
    format!("agent_chat_panel_{}", i64::from(workspace_id))
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct SavedChats {
    chats: Vec<String>,
    active: usize,
}

impl SavedChats {
    fn parse(value: &str) -> Self {
        serde_json::from_str(value).unwrap_or_else(|_| Self {
            chats: vec![value.to_string()],
            active: 0,
        })
    }
}

fn is_panel_chat(item: &dyn ItemHandle, cx: &App) -> bool {
    item.downcast::<ChatView>()
        .is_some_and(|view| !view.read(cx).is_subagent())
}

pub(crate) fn can_drop_in_panel(dragged: &dyn std::any::Any, _: &mut Window, cx: &mut App) -> bool {
    if let Some(tab) = dragged.downcast_ref::<DraggedTab>() {
        return is_panel_chat(tab.item.as_ref(), cx);
    }
    dragged.is::<ExternalPaths>() || dragged.is::<DraggedSelection>()
}

pub struct ChatPanel {
    workspace: WeakEntity<Workspace>,
    pane: Entity<Pane>,
    restoring: bool,
    /// Shown in place of the chats while it is open.
    history: Option<Entity<ChatHistory>>,
    /// How wide the panel was last drawn, which decides how many tabs fit.
    width: Rc<Cell<Option<Pixels>>>,
}

impl ChatPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        let (panel, saved, store) = workspace.update_in(&mut cx, |workspace, window, cx| {
            let saved = workspace
                .database_id()
                .filter(|_| agent_chat_enabled(cx))
                .and_then(|id| {
                    KeyValueStore::global(cx)
                        .read_kvp(&saved_chats_key(id))
                        .log_err()
                        .flatten()
                })
                .map(|value| SavedChats::parse(&value));
            let weak_workspace = cx.entity().downgrade();
            let project = workspace.project().clone();
            let panel = cx.new(|cx| Self::new(weak_workspace, project, window, cx));
            (panel, saved, store_for(workspace, cx))
        })?;
        if let Some(saved) = saved {
            panel.update_in(&mut cx, |panel, window, cx| {
                panel.restore(saved, store, window, cx)
            })?;
        }
        Ok(panel)
    }

    fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pane = cx.new(|cx| {
            let mut pane = Pane::new(
                workspace.clone(),
                project.clone(),
                Default::default(),
                Some(Arc::new(can_drop_in_panel)),
                Box::new(gpui::NoAction),
                false,
                window,
                cx,
            );
            pane.set_can_navigate(false, cx);
            pane.display_nav_history_buttons(None);
            // The panel draws the tabs in its own header.
            pane.set_should_display_tab_bar(|_, _| false);
            pane.set_can_split(Some(Arc::new(|_, _, _, _| false)));
            pane.set_can_toggle_zoom(false, cx);
            pane.set_close_pane_if_empty(false, cx);
            pane.set_zoom_out_on_close(false);
            let languages = Some(project.read(cx).languages().clone());
            workspace::setup_pane_search_bars(languages, pane.toolbar(), window, cx);
            pane
        });
        cx.subscribe_in(&pane, window, Self::handle_pane_event)
            .detach();
        cx.observe(&pane, |_, _, cx| cx.notify()).detach();
        Self {
            workspace,
            pane,
            restoring: false,
            history: None,
            width: Rc::default(),
        }
    }

    fn handle_pane_event(
        &mut self,
        pane: &Entity<Pane>,
        event: &pane::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            pane::Event::AddItem { item } => {
                if !is_panel_chat(item.as_ref(), cx) {
                    self.move_to_center(item.boxed_clone(), window, cx);
                    return;
                }
                if let Some(view) = item.downcast::<ChatView>() {
                    view.update(cx, |view, cx| view.set_docked(true, window, cx));
                }
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        item.added_to_pane(workspace, pane.clone(), window, cx)
                    });
                }
                self.save(cx);
            }
            pane::Event::RemovedItem { item } => {
                if let Some(view) = item.downcast::<ChatView>() {
                    view.update(cx, |view, cx| view.set_docked(false, window, cx));
                }
                self.save(cx);
                if !self.has_content(cx) {
                    cx.emit(PanelEvent::Close);
                }
            }
            pane::Event::ActivateItem { .. } => self.save(cx),
            _ => {}
        }
    }

    fn move_to_center(
        &self,
        item: Box<dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.pane.clone();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            pane.update(cx, |pane, cx| {
                pane.remove_item(item.item_id(), false, false, window, cx)
            });
            workspace
                .update(cx, |workspace, cx| {
                    workspace.add_item_to_active_pane(item, None, true, window, cx)
                })
                .log_err();
        });
    }

    fn restore(
        &mut self,
        saved: SavedChats,
        store: Entity<AgentStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restoring = true;
        cx.spawn_in(window, async move |this, cx| {
            let open = |index: usize, cx: &mut AsyncWindowContext| {
                let opening = saved.chats.get(index).map(|id| {
                    store.update(cx, |store, cx| {
                        store.open_saved_session(id.clone().into(), cx)
                    })
                });
                async move {
                    let session = match opening {
                        Some(opening) => opening.await.log_err(),
                        None => None,
                    };
                    (index, session)
                }
            };
            let mut opening = FuturesUnordered::new();
            opening.push(open(saved.active, cx));
            let mut others_started = false;
            while let Some((index, session)) = opening.next().await {
                if let Some(session) = session {
                    let restored = this.update_in(cx, |this, window, cx| {
                        this.restore_chat(&saved, index, session, &store, window, cx)
                    });
                    if restored.is_err() {
                        return;
                    }
                }
                if !std::mem::replace(&mut others_started, true) {
                    for index in (0..saved.chats.len()).filter(|index| *index != saved.active) {
                        opening.push(open(index, cx));
                    }
                }
            }
            this.update_in(cx, |this, _, cx| {
                this.restoring = false;
                this.save(cx);
                if !this.has_content(cx) {
                    cx.emit(PanelEvent::Close);
                }
            })
            .log_err();
        })
        .detach();
    }

    fn restore_chat(
        &mut self,
        saved: &SavedChats,
        index: usize,
        session: Entity<AgentSession>,
        store: &Entity<AgentStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(center) = self.workspace.upgrade().filter(|_| agent_chat_enabled(cx)) else {
            return;
        };
        let shown_in_tab = center.read(cx).items_of_type::<ChatView>(cx).any(|view| {
            let view = view.read(cx);
            view.session() == &session && !view.is_subagent()
        });
        if shown_in_tab || chat_in_pane(&self.pane, &session, cx).is_some() {
            return;
        }
        let kind = session.read(cx).kind().clone();
        store.update(cx, |store, cx| store.update_agent_if_due(&kind, cx));
        let project = center.read(cx).project().clone();
        let workspace = self.workspace.clone();
        let view =
            cx.new(|cx| ChatView::new(session, store.clone(), project, workspace, window, cx));
        view.update(cx, |view, cx| view.set_docked(true, window, cx));
        let position = self.restored_position(saved, index, cx);
        self.pane.update(cx, |pane, cx| {
            let shown = pane.active_item().map(|item| item.item_id());
            let activate = shown.is_none() || index == saved.active;
            pane.add_item_inner(
                Box::new(view),
                false,
                false,
                activate,
                Some(position),
                window,
                cx,
            );
            // The pane does not move its active index when a tab is inserted before it without activating.
            let shown_at = shown
                .filter(|_| !activate)
                .and_then(|shown| pane.items().position(|item| item.item_id() == shown));
            if let Some(shown_at) = shown_at
                && shown_at != pane.active_item_index()
            {
                pane.activate_item(shown_at, false, false, window, cx);
            }
        });
    }

    fn restored_position(&self, saved: &SavedChats, index: usize, cx: &App) -> usize {
        let saved_positions: Vec<Option<usize>> = self
            .pane
            .read(cx)
            .items()
            .map(|item| {
                let id = &item
                    .downcast::<ChatView>()?
                    .read(cx)
                    .session()
                    .read(cx)
                    .metadata()
                    .id;
                saved.chats.iter().position(|chat| chat == id)
            })
            .collect();
        let comes_before = |position: &Option<usize>| position.is_some_and(|saved| saved < index);
        let comes_after = |position: &Option<usize>| position.is_some_and(|saved| saved > index);
        match saved_positions.iter().rposition(comes_before) {
            Some(previous) => previous + 1,
            None => saved_positions
                .iter()
                .position(comes_after)
                .unwrap_or(saved_positions.len()),
        }
    }

    pub(crate) fn pane(&self) -> &Entity<Pane> {
        &self.pane
    }

    pub(crate) fn has_chats(&self, cx: &App) -> bool {
        self.pane.read(cx).items_len() > 0
    }

    fn has_content(&self, cx: &App) -> bool {
        self.has_chats(cx) || self.history.is_some()
    }

    pub(crate) fn workspace(&self) -> &WeakEntity<Workspace> {
        &self.workspace
    }

    pub(crate) fn width(&self, _: &App) -> Pixels {
        self.width.get().unwrap_or(px(crate::orbit::PANEL_WIDTH_PX))
    }

    pub(crate) fn history(&self) -> Option<&Entity<ChatHistory>> {
        self.history.as_ref()
    }

    pub(crate) fn show_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.is_some() {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let store = workspace.update(cx, |workspace, cx| store_for(workspace, cx));
        let project = workspace.read(cx).project().clone();
        let workspace = self.workspace.clone();
        let width = self.width.clone();
        self.history =
            Some(cx.new(|cx| ChatHistory::new(store, project, workspace, width, window, cx)));
        cx.notify();
    }

    pub(crate) fn hide_history(&mut self, cx: &mut Context<Self>) {
        if self.history.take().is_some() {
            if !self.has_content(cx) && !self.restoring {
                cx.emit(PanelEvent::Close);
            }
            cx.notify();
        }
    }

    pub(crate) fn activate_chat(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane.update(cx, |pane, cx| {
            pane.activate_item(index, true, true, window, cx)
        });
    }

    pub(crate) fn active_chat(&self, cx: &App) -> Option<Entity<ChatView>> {
        self.pane.read(cx).active_item()?.downcast::<ChatView>()
    }

    fn saved_chats(&self, cx: &App) -> SavedChats {
        let pane = self.pane.read(cx);
        SavedChats {
            chats: pane
                .items_of_type::<ChatView>()
                .map(|view| view.read(cx).session().read(cx).metadata().id.clone())
                .collect(),
            active: pane.active_item_index(),
        }
    }

    fn save(&self, cx: &App) {
        if self.restoring {
            return;
        }
        let Some(workspace_id) = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).database_id())
        else {
            return;
        };
        let key = saved_chats_key(workspace_id);
        let saved = self.saved_chats(cx);
        let value = (!saved.chats.is_empty())
            .then(|| serde_json::to_string(&saved).log_err())
            .flatten();
        let db = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move {
            match value {
                Some(value) => db.write_kvp(key, value).await,
                None => db.delete_kvp(key).await,
            }
        });
    }
}

impl EventEmitter<PanelEvent> for ChatPanel {}

impl Focusable for ChatPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.history {
            Some(history) => history.focus_handle(cx),
            None => self.pane.focus_handle(cx),
        }
    }
}

impl Render for ChatPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut key_context = KeyContext::default();
        key_context.add("ChatPanel");
        key_context.add("AgentChat");
        let root = match &self.history {
            Some(_) => div(),
            None => workspace::wrap_div_with_pane_search_actions(div(), self.pane.clone(), cx),
        };
        let root = root
            .key_context(key_context)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.track_width(cx));
        match self.history.clone() {
            Some(history) => root.child(history),
            None => root.child(self.render_header(window, cx)).child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .size_full()
                    .child(self.pane.clone()),
            ),
        }
    }
}

impl ChatPanel {
    fn track_width(&self, cx: &Context<Self>) -> impl IntoElement {
        let width = self.width.clone();
        let panel = cx.entity().downgrade();
        gpui::canvas(
            move |bounds, _, cx| {
                if width.replace(Some(bounds.size.width)) != Some(bounds.size.width) {
                    cx.defer(move |cx| {
                        panel.update(cx, |_, cx| cx.notify()).log_err();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }
}

impl Panel for ChatPanel {
    fn persistent_name() -> &'static str {
        "Chat Panel"
    }

    fn panel_key() -> &'static str {
        CHAT_PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        match AgentChatSettings::get_global(cx).chat_panel_dock {
            DockSide::Left => DockPosition::Left,
            DockSide::Right => DockPosition::Right,
        }
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let dock = match position {
            DockPosition::Left => DockSide::Left,
            DockPosition::Right | DockPosition::Bottom => DockSide::Right,
        };
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
            content
                .namespace_mut::<crate::agent_chat_settings::AgentChatSettingsContent>()
                .chat_panel_dock = Some(dock);
        });
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(crate::orbit::PANEL_WIDTH_PX)
    }

    fn responsive_default_width(&self, _available_width: Pixels) -> Option<Pixels> {
        Some(px(crate::orbit::PANEL_WIDTH_PX))
    }

    /// Orbit floats over the editor instead of squeezing it under 560 (Orbit card).
    fn overlay_when_center_below(&self) -> Option<Pixels> {
        Some(px(crate::orbit::EDITOR_MIN_PX))
    }

    fn min_size(&self, window: &Window, _: &App) -> Option<Pixels> {
        Some(px(crate::orbit::PANEL_MIN_PX) * (window.rem_size() / px(16.)).max(1.))
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        None
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Chat Panel")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleChatPanel)
    }

    fn activation_priority(&self) -> u32 {
        9
    }

    fn pane(&self) -> Option<Entity<Pane>> {
        Some(self.pane.clone())
    }

    fn enabled(&self, cx: &App) -> bool {
        agent_chat_enabled(cx) && (self.has_content(cx) || self.restoring)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        let empty = !self.has_content(cx) && !self.restoring;
        if active && (empty || !agent_chat_enabled(cx)) {
            cx.emit(PanelEvent::Close);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{chats::chat_view_for, session::tests::new_store};
    use gpui::{TestAppContext, VisualTestContext};
    use project::FakeFs;

    pub(crate) struct Setup {
        pub workspace: Entity<Workspace>,
        pub panel: Entity<ChatPanel>,
        pub store: Entity<AgentStore>,
        project: Entity<Project>,
        directory: tempfile::TempDir,
    }

    pub(crate) async fn setup(cx: &mut TestAppContext) -> (Setup, &mut VisualTestContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
            init(cx);
            // Orbit's actions are registered from the crate init, which this
            // panel fixture does not call.
            crate::orbit::init(cx);
            // Tests in one process share the key-value store, so another test may have
            // persisted that chats open in the panel.
            cx.set_global(OpensInPanel(false));
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = cx.entity().downgrade();
            let project = workspace.project().clone();
            let panel = cx.new(|cx| ChatPanel::new(weak_workspace, project, window, cx));
            workspace.add_panel(panel.clone(), window, cx);
            panel
        });
        (
            Setup {
                workspace,
                panel,
                store,
                project,
                directory,
            },
            cx,
        )
    }

    pub(crate) fn new_session(setup: &Setup, cx: &mut VisualTestContext) -> Entity<AgentSession> {
        setup.store.update(cx, |store, cx| {
            store.create_session(
                plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
                setup.directory.path().to_path_buf(),
                cx,
            )
        })
    }

    fn open_tab(setup: &Setup, cx: &mut VisualTestContext) -> Entity<ChatView> {
        let session = new_session(setup, cx);
        setup.workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = cx.entity().downgrade();
            let (store, project) = (setup.store.clone(), setup.project.clone());
            let view =
                cx.new(|cx| ChatView::new(session, store, project, weak_workspace, window, cx));
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        })
    }

    fn dock(setup: &Setup, view: &Entity<ChatView>, cx: &mut VisualTestContext) {
        setup.workspace.update_in(cx, |workspace, window, cx| {
            move_chat_to_panel(workspace, view.clone(), window, cx)
        });
        cx.run_until_parked();
    }

    fn undock(setup: &Setup, view: &Entity<ChatView>, cx: &mut VisualTestContext) {
        setup.workspace.update_in(cx, |workspace, window, cx| {
            move_chat_to_tab(workspace, view.clone(), window, cx)
        });
        cx.run_until_parked();
    }

    fn tabs(setup: &Setup, cx: &mut VisualTestContext) -> Vec<Entity<ChatView>> {
        setup.workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<ChatView>(cx).collect()
        })
    }

    pub(crate) fn docked(setup: &Setup, cx: &mut VisualTestContext) -> Vec<Entity<ChatView>> {
        setup.panel.read_with(cx, |panel, cx| {
            panel.pane.read(cx).items_of_type::<ChatView>().collect()
        })
    }

    fn active(setup: &Setup, cx: &mut VisualTestContext) -> Option<Entity<ChatView>> {
        setup.panel.read_with(cx, |panel, cx| panel.active_chat(cx))
    }

    fn is_docked(view: &Entity<ChatView>, cx: &mut VisualTestContext) -> bool {
        view.read_with(cx, |view, _| view.is_docked())
    }

    pub(crate) fn panel_open(setup: &Setup, cx: &mut VisualTestContext) -> bool {
        setup
            .workspace
            .read_with(cx, |workspace, cx| panel_is_visible(workspace, cx))
    }

    #[gpui::test]
    async fn chats_move_between_tabs_and_panel_tabs(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let first = open_tab(&setup, cx);
        let second = open_tab(&setup, cx);
        dock(&setup, &first, cx);
        dock(&setup, &second, cx);
        assert!(tabs(&setup, cx).is_empty());
        assert_eq!(docked(&setup, cx), vec![first.clone(), second.clone()]);
        assert_eq!(active(&setup, cx), Some(second.clone()));
        assert!(is_docked(&first, cx) && is_docked(&second, cx));
        assert!(panel_open(&setup, cx));
        let found = setup.workspace.read_with(cx, |workspace, cx| {
            chat_view_for(workspace, first.read(cx).session(), cx)
        });
        assert_eq!(found, Some(first.clone()));

        undock(&setup, &first, cx);
        assert_eq!(tabs(&setup, cx), vec![first.clone()]);
        assert_eq!(docked(&setup, cx), vec![second.clone()]);
        assert!(!is_docked(&first, cx));
        assert!(panel_open(&setup, cx));

        undock(&setup, &second, cx);
        assert!(docked(&setup, cx).is_empty());
        assert_eq!(tabs(&setup, cx).len(), 2);
        assert!(!panel_open(&setup, cx));
    }

    #[gpui::test]
    async fn the_chat_moves_itself_both_ways(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let chat = open_tab(&setup, cx);
        chat.update_in(cx, |chat, window, cx| {
            chat.move_to_panel(&MoveChatToPanel, window, cx)
        });
        cx.run_until_parked();
        assert!(tabs(&setup, cx).is_empty());
        assert_eq!(docked(&setup, cx), vec![chat.clone()]);

        chat.update_in(cx, |chat, window, cx| {
            chat.move_to_tab(&MoveChatToTab, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(tabs(&setup, cx), vec![chat.clone()]);
        assert!(docked(&setup, cx).is_empty());
    }

    #[gpui::test]
    async fn the_docked_flag_follows_the_pane_a_chat_is_dragged_into(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let chat = open_tab(&setup, cx);
        let center = setup
            .workspace
            .read_with(cx, |workspace, _| workspace.active_pane().clone());
        let panel_pane = setup.panel.read_with(cx, |panel, _| panel.pane.clone());
        cx.update(|window, cx| {
            workspace::move_item(&center, &panel_pane, chat.entity_id(), 0, true, window, cx)
        });
        cx.run_until_parked();
        assert!(is_docked(&chat, cx));
        assert_eq!(docked(&setup, cx), vec![chat.clone()]);

        cx.update(|window, cx| {
            workspace::move_item(&panel_pane, &center, chat.entity_id(), 0, true, window, cx)
        });
        cx.run_until_parked();
        assert!(!is_docked(&chat, cx));
        assert_eq!(tabs(&setup, cx), vec![chat]);
        assert!(!panel_open(&setup, cx));
    }

    #[gpui::test]
    async fn deleting_a_docked_chat_closes_only_its_tab(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let kept = open_tab(&setup, cx);
        let deleted = open_tab(&setup, cx);
        dock(&setup, &kept, cx);
        dock(&setup, &deleted, cx);
        let id = deleted.read_with(cx, |chat, cx| chat.session().read(cx).metadata().id.clone());
        setup
            .store
            .update(cx, |store, cx| store.delete_session(&id, cx));
        cx.run_until_parked();
        assert_eq!(docked(&setup, cx), vec![kept]);
        assert!(tabs(&setup, cx).is_empty());
    }

    #[gpui::test]
    async fn closing_agent_chats_empties_the_panel(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let first = open_tab(&setup, cx);
        let second = open_tab(&setup, cx);
        dock(&setup, &first, cx);
        dock(&setup, &second, cx);
        cx.update(|_, cx| cx.defer(crate::close_agent_chats));
        cx.run_until_parked();
        assert!(docked(&setup, cx).is_empty());
        assert!(tabs(&setup, cx).is_empty());
        assert!(!panel_open(&setup, cx));
    }

    #[gpui::test]
    async fn picking_a_chat_opens_it_as_a_panel_tab(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let first = open_tab(&setup, cx);
        dock(&setup, &first, cx);

        let unopened = new_session(&setup, cx);
        setup.workspace.update_in(cx, |workspace, window, cx| {
            show_chat_in_panel(workspace, unopened.clone(), setup.store.clone(), window, cx)
        });
        cx.run_until_parked();
        let sessions: Vec<_> = docked(&setup, cx)
            .iter()
            .map(|view| view.read_with(cx, |view, _| view.session().clone()))
            .collect();
        let first_session = first.read_with(cx, |view, _| view.session().clone());
        assert_eq!(sessions, vec![first_session.clone(), unopened.clone()]);

        setup.workspace.update_in(cx, |workspace, window, cx| {
            show_chat_in_panel(workspace, first_session, setup.store.clone(), window, cx)
        });
        cx.run_until_parked();
        assert_eq!(docked(&setup, cx).len(), 2);
        assert_eq!(active(&setup, cx), Some(first.clone()));

        let tab = open_tab(&setup, cx);
        let tab_session = tab.read_with(cx, |view, _| view.session().clone());
        setup.workspace.update_in(cx, |workspace, window, cx| {
            show_chat_in_panel(workspace, tab_session, setup.store.clone(), window, cx)
        });
        cx.run_until_parked();
        assert_eq!(docked(&setup, cx).len(), 3);
        assert_eq!(active(&setup, cx), Some(tab));
        assert!(tabs(&setup, cx).is_empty());
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        // The first frame measures the panel, the second lays out the tabs that fit.
        for _ in 0..2 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    async fn the_header_shows_tabs_that_fit_and_a_click_switches(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        cx.update(|_, cx| cx.set_reduce_motion(true));
        cx.simulate_resize(gpui::size(px(1512.), px(982.)));
        let first = open_tab(&setup, cx);
        dock(&setup, &first, cx);
        draw(cx);
        assert!(
            cx.debug_bounds("orbit-tab-0").is_none(),
            "one chat needs no tab"
        );

        let second = open_tab(&setup, cx);
        dock(&setup, &second, cx);
        draw(cx);
        assert!(cx.debug_bounds("orbit-tab-1").is_some());
        let tab = cx.debug_bounds("orbit-tab-0").expect("the other tab");
        cx.simulate_click(tab.center(), gpui::Modifiers::none());
        draw(cx);
        assert_eq!(active(&setup, cx), Some(first));

        for _ in 0..3 {
            let chat = open_tab(&setup, cx);
            dock(&setup, &chat, cx);
        }
        draw(cx);
        let open = setup
            .panel
            .read_with(cx, |panel, cx| panel.pane.read(cx).active_item_index());
        let tabs = [
            "orbit-tab-0",
            "orbit-tab-1",
            "orbit-tab-2",
            "orbit-tab-3",
            "orbit-tab-4",
        ];
        let shown: Vec<usize> = (0..tabs.len())
            .filter(|index| cx.debug_bounds(tabs[*index]).is_some())
            .collect();
        assert!(shown.contains(&open), "the open chat is always there");
        assert!(shown.len() < tabs.len(), "the rest sit behind the count");
    }

    #[gpui::test]
    async fn a_new_chat_reuses_the_one_nothing_was_said_in(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let chat = open_tab(&setup, cx);
        dock(&setup, &chat, cx);
        let kind = plugin_agent_claude::CLAUDE_CODE_PROFILE_ID;
        let reused = setup.workspace.update_in(cx, |workspace, window, cx| {
            open_new_chat_in_panel(workspace, kind, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(reused, Some(chat.clone()));
        assert_eq!(docked(&setup, cx), vec![chat]);
    }

    #[gpui::test]
    async fn responsive_chat_keeps_the_same_view_when_resized(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        // Widths are read right after docking, so the 240ms dock slide is turned off.
        cx.update(|_, cx| cx.set_reduce_motion(true));
        let chat = open_tab(&setup, cx);
        dock(&setup, &chat, cx);
        // Orbit card: Orbit stays 400 and floats over the editor where docking would leave the
        // editor under 560.
        for (width, height, chat_width) in
            [(1512., 982., 400.), (1280., 800., 400.), (900., 768., 400.)]
        {
            cx.simulate_resize(gpui::size(px(width), px(height)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(
                cx.debug_bounds("right-dock").expect("chat dock").size.width,
                px(chat_width)
            );
            assert_eq!(active(&setup, cx), Some(chat.clone()));
        }
    }

    #[gpui::test]
    async fn close_button_and_toggle_orbit_open_and_close_the_dock(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        cx.update(|_, cx| cx.set_reduce_motion(true));
        let chat = open_tab(&setup, cx);
        dock(&setup, &chat, cx);
        cx.simulate_resize(gpui::size(px(1512.), px(982.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let close = cx.debug_bounds("orbit-header-close").expect("close button");
        cx.simulate_click(close.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!panel_open(&setup, cx));
        assert!(cx.debug_bounds("orbit-header-close").is_none());
        assert!(dock_is_offscreen(cx));

        setup.workspace.update_in(cx, |workspace, window, cx| {
            window.focus(&workspace.active_pane().focus_handle(cx), cx)
        });
        cx.dispatch_action(moon_actions::agent::ToggleOrbit);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(panel_open(&setup, cx));
        assert!(cx.debug_bounds("orbit-header-close").is_some());
        assert!(
            cx.debug_bounds("right-dock")
                .is_some_and(|bounds| bounds.size.width > px(0.))
        );

        setup.workspace.update_in(cx, |workspace, window, cx| {
            window.focus(&workspace.active_pane().focus_handle(cx), cx)
        });
        cx.dispatch_action(moon_actions::agent::ToggleOrbit);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!panel_open(&setup, cx));
        assert!(cx.debug_bounds("orbit-header-close").is_none());
        assert!(dock_is_offscreen(cx));
    }

    /// A closed dock stays in the tree so its focus handle remains mounted, with no width.
    fn dock_is_offscreen(cx: &mut VisualTestContext) -> bool {
        cx.debug_bounds("right-dock")
            .is_none_or(|bounds| bounds.size.width == px(0.))
    }

    #[gpui::test]
    async fn closing_the_last_panel_tab_closes_the_panel(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let chat = open_tab(&setup, cx);
        dock(&setup, &chat, cx);
        let panel_pane = setup.panel.read_with(cx, |panel, _| panel.pane.clone());
        panel_pane
            .update_in(cx, |pane, window, cx| {
                pane.close_item_by_id(chat.entity_id(), workspace::SaveIntent::Skip, window, cx)
            })
            .await
            .expect("chat closes");
        cx.run_until_parked();
        assert!(docked(&setup, cx).is_empty());
        assert!(!panel_open(&setup, cx));
        assert!(
            !setup
                .panel
                .read_with(cx, |panel, cx| Panel::enabled(panel, cx))
        );
    }

    fn toggle_panel(setup: &Setup, cx: &mut VisualTestContext) {
        setup.workspace.update_in(cx, |workspace, window, cx| {
            window.focus(&workspace.active_pane().focus_handle(cx), cx)
        });
        cx.dispatch_action(ToggleChatPanel);
    }

    #[gpui::test]
    async fn the_panel_never_opens_empty(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        toggle_panel(&setup, cx);
        cx.run_until_parked();
        assert!(!panel_open(&setup, cx));

        let chat = open_tab(&setup, cx);
        dock(&setup, &chat, cx);
        assert!(panel_open(&setup, cx));
        setup.workspace.update_in(cx, |workspace, window, cx| {
            workspace.close_panel::<ChatPanel>(window, cx)
        });
        cx.run_until_parked();
        assert!(!panel_open(&setup, cx));
        toggle_panel(&setup, cx);
        cx.run_until_parked();
        assert!(panel_open(&setup, cx));

        undock(&setup, &chat, cx);
        assert!(!panel_open(&setup, cx));
        toggle_panel(&setup, cx);
        cx.run_until_parked();
        assert!(!panel_open(&setup, cx));
    }

    #[gpui::test]
    async fn chats_open_where_the_last_one_was(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let opens_in_panel = |cx: &mut VisualTestContext| {
            setup
                .workspace
                .read_with(cx, |workspace, cx| should_open_in_panel(workspace, cx))
        };
        assert!(!opens_in_panel(cx));

        let chat = open_tab(&setup, cx);
        dock(&setup, &chat, cx);
        assert!(opens_in_panel(cx));

        setup.workspace.update_in(cx, |workspace, window, cx| {
            workspace.close_panel::<ChatPanel>(window, cx)
        });
        assert!(opens_in_panel(cx));

        undock(&setup, &chat, cx);
        assert!(!opens_in_panel(cx));
    }

    #[gpui::test]
    async fn moving_the_only_tab_of_a_split_keeps_the_other_chats(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let stays = open_tab(&setup, cx);
        let in_split = open_tab(&setup, cx);
        setup.workspace.update_in(cx, |workspace, window, cx| {
            workspace.split_item(
                workspace::SplitDirection::Right,
                Box::new(in_split.clone()),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        dock(&setup, &in_split, cx);
        assert_eq!(docked(&setup, cx), vec![in_split]);
        assert_eq!(tabs(&setup, cx), vec![stays]);
    }

    #[gpui::test]
    async fn an_empty_panel_is_disabled_so_its_dock_moves_on(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let enabled = |cx: &mut VisualTestContext| {
            setup
                .panel
                .read_with(cx, |panel, cx| Panel::enabled(panel, cx))
        };
        assert!(!enabled(cx));
        let chat = open_tab(&setup, cx);
        dock(&setup, &chat, cx);
        assert!(enabled(cx));
        undock(&setup, &chat, cx);
        assert!(!enabled(cx));
        assert!(!panel_open(&setup, cx));
    }

    #[gpui::test]
    async fn the_panel_remembers_its_tabs_and_the_active_one(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let first = open_tab(&setup, cx);
        let second = open_tab(&setup, cx);
        dock(&setup, &first, cx);
        dock(&setup, &second, cx);
        setup.workspace.update_in(cx, |workspace, window, cx| {
            reveal_chat(workspace, &first, window, cx)
        });
        cx.run_until_parked();
        let id = |view: &Entity<ChatView>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| view.session().read(cx).metadata().id.clone())
        };
        let expected = SavedChats {
            chats: vec![id(&first, cx), id(&second, cx)],
            active: 0,
        };
        let saved = setup.panel.read_with(cx, |panel, cx| panel.saved_chats(cx));
        assert_eq!(saved, expected);
        let encoded = serde_json::to_string(&saved).expect("saved chats encode");
        assert_eq!(SavedChats::parse(&encoded), expected);
    }

    #[gpui::test]
    async fn restoring_reopens_saved_tabs_except_ones_open_elsewhere(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let first = new_session(&setup, cx);
        let second = new_session(&setup, cx);
        let in_tab = open_tab(&setup, cx);
        let id = |session: &Entity<AgentSession>, cx: &mut VisualTestContext| {
            session.read_with(cx, |session, _| session.metadata().id.clone())
        };
        let in_tab_session = in_tab.read_with(cx, |view, _| view.session().clone());
        let saved = SavedChats {
            chats: vec![id(&first, cx), id(&in_tab_session, cx), id(&second, cx)],
            active: 2,
        };
        setup.panel.update_in(cx, |panel, window, cx| {
            panel.restore(saved, setup.store.clone(), window, cx)
        });
        cx.run_until_parked();
        let restored: Vec<_> = docked(&setup, cx)
            .iter()
            .map(|view| view.read_with(cx, |view, _| view.session().clone()))
            .collect();
        assert_eq!(restored, vec![first, second.clone()]);
        let active_session =
            active(&setup, cx).map(|view| view.read_with(cx, |view, _| view.session().clone()));
        assert_eq!(active_session, Some(second));
        assert!(docked(&setup, cx).iter().all(|view| is_docked(view, cx)));
        assert_eq!(tabs(&setup, cx), vec![in_tab]);
    }

    #[gpui::test]
    async fn restoring_shows_the_active_chat_first_and_keeps_the_saved_order(
        cx: &mut TestAppContext,
    ) {
        use std::{cell::RefCell, rc::Rc};

        let (setup, cx) = setup(cx).await;
        let sessions = [
            new_session(&setup, cx),
            new_session(&setup, cx),
            new_session(&setup, cx),
        ];
        let ids: Vec<String> = sessions
            .iter()
            .map(|session| session.read_with(cx, |session, _| session.metadata().id.clone()))
            .collect();
        let panel_pane = setup.panel.read_with(cx, |panel, _| panel.pane.clone());
        let added = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update(|_, cx| {
            let added = added.clone();
            cx.subscribe(&panel_pane, move |_, event: &pane::Event, cx| {
                if let pane::Event::AddItem { item } = event
                    && let Some(view) = item.downcast::<ChatView>()
                {
                    let id = view.read(cx).session().read(cx).metadata().id.clone();
                    added.borrow_mut().push(id);
                }
            })
        });

        let saved = SavedChats {
            chats: ids.clone(),
            active: 1,
        };
        setup.panel.update_in(cx, |panel, window, cx| {
            panel.restore(saved, setup.store.clone(), window, cx)
        });
        cx.run_until_parked();

        assert_eq!(added.borrow().first(), Some(&ids[1]));
        assert_eq!(added.borrow().len(), 3);
        let restored: Vec<_> = docked(&setup, cx)
            .iter()
            .map(|view| view.read_with(cx, |view, _| view.session().clone()))
            .collect();
        assert_eq!(restored, sessions.to_vec());
        let active_session =
            active(&setup, cx).map(|view| view.read_with(cx, |view, _| view.session().clone()));
        assert_eq!(active_session, Some(sessions[1].clone()));
        let saved = setup.panel.read_with(cx, |panel, cx| {
            assert!(!panel.restoring);
            panel.saved_chats(cx)
        });
        assert_eq!(
            saved,
            SavedChats {
                chats: ids,
                active: 1
            }
        );
    }

    #[gpui::test]
    async fn only_chat_tabs_can_be_dropped_into_the_panel(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let chat = open_tab(&setup, cx);
        let center = setup
            .workspace
            .read_with(cx, |workspace, _| workspace.active_pane().clone());
        let other = cx.new(workspace::item::test::TestItem::new);
        let dragged = |item: Box<dyn workspace::ItemHandle>| DraggedTab {
            pane: center.clone(),
            item,
            ix: 0,
            detail: 0,
            is_active: true,
        };
        let chat_tab = dragged(Box::new(chat));
        let other_tab = dragged(Box::new(other));
        cx.update(|window, cx| {
            assert!(can_drop_in_panel(&chat_tab, window, cx));
            assert!(!can_drop_in_panel(&other_tab, window, cx));
            assert!(can_drop_in_panel(&ExternalPaths::default(), window, cx));
            let entry = project::ProjectEntryId::from_usize(1);
            assert!(!can_drop_in_panel(&entry, window, cx));
        });
    }

    #[gpui::test]
    async fn anything_but_a_chat_landing_in_the_panel_moves_to_the_center(cx: &mut TestAppContext) {
        let (setup, cx) = setup(cx).await;
        let chat = open_tab(&setup, cx);
        dock(&setup, &chat, cx);
        let file = cx.new(workspace::item::test::TestItem::new);
        let panel_pane = setup.panel.read_with(cx, |panel, _| panel.pane.clone());
        panel_pane.update_in(cx, |pane, window, cx| {
            pane.add_item(Box::new(file.clone()), true, true, None, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(docked(&setup, cx), vec![chat]);
        let in_center = setup.workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_pane()
                .read(cx)
                .index_for_item(&file)
                .is_some()
        });
        assert!(in_center);
        assert!(panel_open(&setup, cx));
    }

    #[test]
    fn a_single_saved_chat_from_before_tabs_still_restores() {
        assert_eq!(
            SavedChats::parse("chat-1"),
            SavedChats {
                chats: vec!["chat-1".into()],
                active: 0,
            }
        );
    }

    #[gpui::test]
    async fn ask_agent_about_selection_reveals_panel_attaches_context_and_focuses_composer(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("temporary directory");
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
            init(cx);
        });
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/proj",
            serde_json::json!({
                "src": {
                    "main.rs": "fn first() {}\nfn helper() {\n    42\n}\n"
                }
            }),
        )
        .await;
        let project = Project::test(fs, [std::path::Path::new("/proj")], cx).await;
        let worktrees = project.read_with(cx, |project, _| project.worktree_store());
        cx.update(|cx| {
            project::trusted_worktrees::track_worktree_trust(
                worktrees.clone(),
                None,
                None,
                None,
                cx,
            );
            let trusted = project::trusted_worktrees::TrustedWorktrees::try_get_global(cx)
                .expect("trust store");
            let ids: Vec<_> = worktrees
                .read(cx)
                .visible_worktrees(cx)
                .map(|worktree| worktree.read(cx).id())
                .collect();
            trusted.update(cx, |trusted, cx| {
                trusted.trust(
                    &worktrees,
                    ids.into_iter()
                        .map(project::trusted_worktrees::PathTrust::Worktree)
                        .collect(),
                    cx,
                )
            });
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = cx.entity().downgrade();
            let panel = cx.new(|cx| ChatPanel::new(weak_workspace, project.clone(), window, cx));
            workspace.add_panel(panel.clone(), window, cx);
            panel
        });

        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer("/proj/src/main.rs", cx)
            })
            .await
            .expect("open file buffer");
        let file_editor = workspace.update_in(cx, |workspace, window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = Editor::for_buffer(buffer, Some(project.clone()), window, cx);
                editor.change_selections(
                    editor::SelectionEffects::default().nav_history(false),
                    window,
                    cx,
                    |selections| {
                        selections.select_ranges([
                            language::Point::new(1, 0)..language::Point::new(2, 6)
                        ]);
                    },
                );
                editor
            });
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            editor
        });

        let toolbar_item = cx.new(|_| AskAgentToolbarItem::new(workspace.downgrade()));
        let empty_editor = workspace.update_in(cx, |_, window, cx| {
            cx.new(|cx| Editor::multi_line(window, cx))
        });
        let empty_item: Box<dyn ItemHandle> = Box::new(empty_editor);
        let file_item: Box<dyn ItemHandle> = Box::new(file_editor);
        toolbar_item.update_in(cx, |item, window, cx| {
            assert_eq!(
                item.set_active_pane_item(Some(empty_item.as_ref()), window, cx),
                ToolbarItemLocation::Hidden
            );
            assert_eq!(
                item.set_active_pane_item(Some(file_item.as_ref()), window, cx),
                ToolbarItemLocation::PrimaryRight
            );
        });

        workspace.update_in(cx, |_, window, cx| {
            window.dispatch_action(Box::new(AskAgentAboutSelection), cx);
        });
        cx.run_until_parked();

        let is_open = workspace.read_with(cx, |workspace, cx| panel_is_visible(workspace, cx));
        assert!(is_open, "ChatPanel should be revealed");
        let active_chat = panel
            .read_with(cx, |panel, cx| panel.active_chat(cx))
            .expect("active ChatView in ChatPanel");
        active_chat.read_with(cx, |chat, cx| {
            let snippet = chat
                .attached_contexts()
                .first()
                .expect("attached EditorContextSnippet");
            assert_eq!(snippet.display_path.as_ref(), "src/main.rs");
            assert_eq!(snippet.start_line, 2);
            assert_eq!(snippet.end_line, 3);
            assert_eq!(
                snippet.selected_text.as_deref(),
                Some("fn helper() {\n    42")
            );
            assert!(
                chat.session().read(cx).entries().is_empty(),
                "AskAgentAboutSelection must not auto-send"
            );
        });
        cx.update(|window, cx| {
            assert!(
                active_chat
                    .read(cx)
                    .composer_focus_handle(cx)
                    .is_focused(window),
                "composer should be focused"
            );
        });
    }
}
