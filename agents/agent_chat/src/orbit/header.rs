use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement,
    SharedString, WeakEntity, Window, point, px,
};
use settings::Settings as _;
use time::OffsetDateTime;
use ui::{ContextMenu, IconName, PopoverMenu, prelude::*, right_click_menu};
use util::ResultExt as _;
use workspace::{
    ItemHandle as _, SaveIntent,
    item::{Item as _, TabContentParams},
    pane::DraggedTab,
};

use crate::{ChatPanel, ChatView, chat_style::Chip};

use super::{chat_list::ChatList, model, scene};

fn needs_you(view: &Entity<ChatView>, cx: &App) -> bool {
    view.read(cx).session().read(cx).needs_input()
}

impl ChatPanel {
    /// The one row above the chat: its name, or the tabs once there are two chats.
    pub(crate) fn render_header(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chats: Vec<Entity<ChatView>> = self.pane().read(cx).items_of_type().collect();
        let active = self.pane().read(cx).active_item_index();
        let visible = scene::visible_tabs(f32::from(self.width(cx)), chats.len(), active);
        let hidden = chats.len() - visible.len();
        let frame = scene::header_frame(cx).id("orbit-header");
        let frame = match chats.as_slice() {
            [] => frame,
            [chat] => {
                let session = chat.read(cx).session().read(cx);
                let meta = (!session.entries().is_empty()).then(|| {
                    SharedString::from(crate::chats::format_time_ago(
                        session.metadata().updated_at,
                        OffsetDateTime::now_utc().unix_timestamp(),
                    ))
                });
                let logo = model::provider_logo(session.kind(), cx);
                let title = tab_title(chat, true, window, cx);
                frame.child(scene::header_title(Some(logo), title, meta, cx))
            }
            chats => frame.children(visible.iter().filter_map(|index| {
                let chat = chats.get(*index)?;
                Some(self.render_tab(chat, *index, *index == active, window, cx))
            })),
        };
        let hidden_needs_you = chats
            .iter()
            .enumerate()
            .any(|(index, chat)| !visible.contains(&index) && needs_you(chat, cx));
        let panel = cx.weak_entity();
        frame
            .when(hidden > 0, |this| {
                this.child(div().flex_none().pl(px(8.)).child(chat_list_menu(
                    panel.clone(),
                    Chip::new(
                        "orbit-header-overflow",
                        4.,
                        scene::header_overflow(hidden, hidden_needs_you, cx),
                    ),
                    Anchor::TopLeft,
                )))
            })
            .child(scene::header_actions(
                (hidden == 0)
                    .then(|| {
                        chat_list_menu(
                            panel.clone(),
                            Chip::new(
                                "orbit-header-chats",
                                6.,
                                scene::header_action_icon(IconName::Menu, cx),
                            ),
                            Anchor::TopRight,
                        )
                    })
                    .into_iter()
                    .chain([
                        overflow_menu(!chats.is_empty(), cx),
                        close_button("orbit-header-close", cx),
                    ]),
            ))
            .into_any_element()
    }

    fn render_tab(
        &self,
        chat: &Entity<ChatView>,
        index: usize,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = chat.entity_id();
        let colors = cx.theme().colors();
        let logo = model::provider_logo(chat.read(cx).session().read(cx).kind(), cx);
        let logo_color = if active {
            colors.text
        } else {
            colors.text_muted
        };
        let drop_background = colors.drop_target_background;
        let dragged = DraggedTab {
            pane: self.pane().clone(),
            item: chat.boxed_clone(),
            ix: index,
            detail: 0,
            is_active: active,
        };
        let tooltip = chat.read(cx).tab_tooltip_text(cx);
        let close = active.then(|| {
            Chip::new(
                ("orbit-tab-close", index),
                4.,
                div()
                    .size(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(IconName::Close)
                            .size(IconSize::XSmall)
                            .color(Color::Custom(colors.text_placeholder)),
                    ),
            )
            .tooltip(ui_text::text!("Close chat"))
            .on_click(cx.listener(move |this, _, window, cx| this.close_chat(id, window, cx)))
        });
        let tab = scene::header_tab_frame(("orbit-header-tab", id), active, cx)
            .debug_selector(move || format!("orbit-tab-{index}"))
            .child(scene::header_logo(Some(logo), logo_color))
            .child(tab_title(chat, active, window, cx))
            .when(active, |this| this.child(div().flex_1()).children(close))
            .when_some(tooltip, |this, tooltip| {
                this.tooltip(ui::Tooltip::text(tooltip))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.activate_chat(index, window, cx);
            }))
            .on_aux_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    if event.is_middle_click() {
                        this.close_chat(id, window, cx);
                    }
                }),
            )
            .on_drag(dragged, |tab, _, _, cx| cx.new(|_| tab.clone()))
            .drag_over::<DraggedTab>(move |style, _, _, _| style.bg(drop_background))
            .can_drop(crate::chat_panel::can_drop_in_panel)
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                this.pane().clone().update(cx, |pane, cx| {
                    pane.handle_tab_drop(dragged, index, false, window, cx)
                });
            }));
        let panel = cx.weak_entity();
        let chat = chat.downgrade();
        right_click_menu(("orbit-tab-menu", id))
            .trigger(move |_, _, _| tab)
            .menu(move |window, cx| tab_menu(panel.clone(), chat.clone(), window, cx))
            .into_any_element()
    }

    fn close_chat(&self, id: gpui::EntityId, window: &mut Window, cx: &mut Context<Self>) {
        self.pane().clone().update(cx, |pane, cx| {
            pane.close_item_by_id(id, SaveIntent::Skip, window, cx)
                .detach_and_log_err(cx);
        });
    }
}

/// The chat's own tab content, which also carries inline renaming.
fn tab_title(
    chat: &Entity<ChatView>,
    active: bool,
    window: &mut Window,
    cx: &mut Context<ChatPanel>,
) -> AnyElement {
    chat.read(cx).tab_content(
        TabContentParams {
            detail: None,
            selected: active,
            preview: false,
            deemphasized: false,
            max_title_len: None,
            truncate_title_middle: false,
        },
        window,
        cx,
    )
}

fn tab_menu(
    panel: WeakEntity<ChatPanel>,
    chat: WeakEntity<ChatView>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let id = chat.entity_id();
    ContextMenu::build(window, cx, move |menu, _, _| {
        let close = {
            let panel = panel.clone();
            move |window: &mut Window, cx: &mut App| {
                panel
                    .update(cx, |panel, cx| panel.close_chat(id, window, cx))
                    .log_err();
            }
        };
        let close_others = move |window: &mut Window, cx: &mut App| {
            panel
                .update(cx, |panel, cx| {
                    panel.pane().clone().update(cx, |pane, cx| {
                        pane.close_items(window, cx, SaveIntent::Skip, &move |item| item != id)
                            .detach_and_log_err(cx);
                    })
                })
                .log_err();
        };
        let rename = {
            let chat = chat.clone();
            move |window: &mut Window, cx: &mut App| {
                chat.update(cx, |chat, cx| {
                    chat.rename_chat(&crate::RenameChat, window, cx)
                })
                .log_err();
            }
        };
        let open_in_tab = move |window: &mut Window, cx: &mut App| {
            chat.update(cx, |chat, cx| {
                chat.move_to_tab(&crate::MoveChatToTab, window, cx)
            })
            .log_err();
        };
        menu.entry(ui_text::text!("Rename"), None, rename)
            .entry(ui_text::text!("Open in Tab"), None, open_in_tab)
            .separator()
            .entry(ui_text::text!("Close"), None, close)
            .entry(ui_text::text!("Close Others"), None, close_others)
    })
}

fn chat_list_menu(panel: WeakEntity<ChatPanel>, trigger: Chip, anchor: Anchor) -> AnyElement {
    let attach = match anchor {
        Anchor::TopLeft => Anchor::BottomLeft,
        _ => Anchor::BottomRight,
    };
    div()
        .debug_selector(|| "orbit-chat-list".into())
        .child(
            PopoverMenu::new("orbit-chat-list")
                .trigger(trigger.tooltip(ui_text::text!("All chats")))
                .anchor(anchor)
                .attach(attach)
                .offset(point(px(0.), px(6.)))
                .menu(move |window, cx| {
                    let panel = panel.upgrade()?;
                    Some(cx.new(|cx| ChatList::new(panel, window, cx)))
                }),
        )
        .into_any_element()
}

pub(crate) fn overflow_menu(has_chat: bool, cx: &App) -> AnyElement {
    PopoverMenu::new("orbit-header-menu")
        .trigger(
            Chip::new(
                "orbit-header-menu-trigger",
                6.,
                scene::header_action_icon(IconName::Ellipsis, cx),
            )
            .tooltip(ui_text::text!("More")),
        )
        .anchor(Anchor::TopRight)
        .attach(Anchor::BottomRight)
        .offset(point(px(0.), px(6.)))
        .menu(move |window, cx| {
            Some(ContextMenu::build(window, cx, move |menu, _, _| {
                menu.submenu(ui_text::text!("New Chat"), |menu, _, cx| {
                    new_chat_entries(menu, cx)
                })
                .when(has_chat, |menu| {
                    menu.entry(ui_text::text!("Open in Tab"), None, |window, cx| {
                        super::with_workspace(window, cx, |workspace, window, cx| {
                            let active_chat = workspace
                                .panel::<ChatPanel>(cx)
                                .and_then(|panel| panel.read(cx).active_chat(cx));
                            if let Some(view) = active_chat {
                                crate::chat_panel::move_chat_to_tab(workspace, view, window, cx);
                            }
                        });
                    })
                })
                .entry(ui_text::text!("Chat History"), None, |window, cx| {
                    super::with_workspace(window, cx, crate::history::open);
                })
                .separator()
                .entry(ui_text::text!("Agent Settings"), None, |window, cx| {
                    crate::chats::open_agent_chat_settings(window, cx);
                })
            }))
        })
        .into_any_element()
}

pub(crate) fn new_chat_entries(menu: ContextMenu, cx: &App) -> ContextMenu {
    let registry = agent_spi::agent_registry(cx);
    let agents = crate::AgentChatSettings::get_global(cx).visible_agents(cx);
    agents.into_iter().fold(menu, |menu, kind| {
        let label = registry.display_name(&kind);
        menu.entry(label, None, move |window, cx| {
            let kind = kind.clone();
            super::with_workspace(window, cx, move |workspace, window, cx| {
                crate::chat_panel::open_new_chat_in_panel(workspace, kind, window, cx);
            });
        })
    })
}

pub(crate) fn close_button(id: &'static str, cx: &App) -> AnyElement {
    div()
        .debug_selector(move || id.into())
        .child(
            Chip::new(id, 6., scene::header_action_icon(IconName::Close, cx))
                .tooltip(ui_text::text!("Close"))
                .on_click(|_event, window, cx| {
                    super::with_workspace(window, cx, |workspace, window, cx| {
                        workspace.close_panel::<ChatPanel>(window, cx);
                    });
                }),
        )
        .into_any_element()
}
