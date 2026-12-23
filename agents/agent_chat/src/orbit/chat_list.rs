use editor::{Editor, EditorEvent};
use gpui::{
    AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, IntoElement, ParentElement, Render, SharedString, Subscription, WeakEntity, Window,
    px,
};
use time::OffsetDateTime;
use ui::{IconName, prelude::*};
use util::ResultExt as _;

use crate::{
    ChatPanel, ChatView,
    chat_style::{MENU_ITEM_RADIUS, hairline, popover_card, selected_row, text_faint, ui},
    chats::{chat_roots, format_time_ago, store_for},
};

use super::{model, scene};

const LIST_WIDTH: f32 = 340.;
const LIST_MAX_HEIGHT: f32 = 420.;
const RECENTLY_CLOSED: usize = 5;

#[derive(Clone)]
enum Target {
    Open(WeakEntity<ChatView>),
    Closed(String),
    History,
}

struct Row {
    target: Target,
    logo: IconName,
    title: SharedString,
    status: SharedString,
    needs_you: bool,
    current: bool,
}

/// Every open chat, the ones closed last, and the way into the history.
pub(crate) struct ChatList {
    panel: WeakEntity<ChatPanel>,
    search: Entity<Editor>,
    open: Vec<Row>,
    closed: Vec<Row>,
    selected: usize,
    _subscription: Subscription,
}

impl ChatList {
    pub(super) fn new(
        panel: Entity<ChatPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&ui_text::text!("Search chats"), window, cx);
            editor
        });
        let subscription = cx.subscribe(&search, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.selected = 0;
                cx.notify();
            }
        });
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let pane = panel.read(cx).pane().read(cx);
        let active = pane.active_item().map(|item| item.item_id());
        let chats: Vec<Entity<ChatView>> = pane.items_of_type().collect();
        let open: Vec<Row> = chats
            .iter()
            .map(|chat| {
                let session = chat.read(cx).session().read(cx);
                Row {
                    target: Target::Open(chat.downgrade()),
                    logo: model::provider_logo(session.kind(), cx),
                    title: chat.read(cx).title(cx),
                    status: if session.entries().is_empty() {
                        ui_text::text!("Not started")
                    } else {
                        format_time_ago(session.metadata().updated_at, now).into()
                    },
                    needs_you: session.needs_input(),
                    current: active == Some(chat.entity_id()),
                }
            })
            .collect();
        let closed = panel
            .read(cx)
            .workspace()
            .upgrade()
            .map(|workspace| recently_closed(&workspace, now, cx))
            .unwrap_or_default();
        Self {
            panel: panel.downgrade(),
            search,
            selected: open.iter().position(|row| row.current).unwrap_or(0),
            open,
            closed,
            _subscription: subscription,
        }
    }

    fn matching<'a>(&self, rows: &'a [Row], cx: &App) -> Vec<&'a Row> {
        let query = self.search.read(cx).text(cx).trim().to_lowercase();
        rows.iter()
            .filter(|row| query.is_empty() || row.title.to_lowercase().contains(&query))
            .collect()
    }

    fn targets(&self, cx: &App) -> Vec<Target> {
        self.matching(&self.open, cx)
            .into_iter()
            .chain(self.matching(&self.closed, cx))
            .map(|row| row.target.clone())
            .chain([Target::History])
            .collect()
    }

    fn select(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = self.targets(cx).len() as isize;
        self.selected = (self.selected as isize + step).rem_euclid(count) as usize;
        cx.notify();
    }

    fn open_target(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Open(chat) => {
                self.panel
                    .update(cx, |panel, cx| {
                        let index = chat
                            .upgrade()
                            .and_then(|chat| panel.pane().read(cx).index_for_item(&chat));
                        if let Some(index) = index {
                            panel.activate_chat(index, window, cx);
                        }
                    })
                    .log_err();
            }
            Target::Closed(id) => {
                super::with_workspace(window, cx, move |workspace, window, cx| {
                    crate::chats::open_chat_by_id(workspace, id, window, cx);
                })
            }
            Target::History => super::with_workspace(window, cx, crate::history::open),
        }
        cx.emit(DismissEvent);
    }

    fn render_row(&self, row: &Row, index: usize, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let target = row.target.clone();
        let selected = index == self.selected;
        let background = selected_row(cx);
        let hover = colors.element_hover;
        h_flex()
            .id(("orbit-chat-row", index))
            .debug_selector(move || format!("orbit-chat-row-{index}"))
            .h(px(28.))
            .px(px(8.))
            .gap(px(8.))
            .rounded(px(MENU_ITEM_RADIUS))
            .cursor_pointer()
            .when(selected, |this| this.bg(background))
            .when(!selected, |this| this.hover(move |style| style.bg(hover)))
            .when(row.current, |this| this.font_weight(FontWeight::MEDIUM))
            .child(scene::header_logo(Some(row.logo), colors.text))
            .child(div().flex_1().min_w_0().truncate().child(row.title.clone()))
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(6.))
                    .text_size(ui(11.))
                    .text_color(text_faint(cx))
                    .when(row.needs_you, |this| {
                        this.child(scene::needs_you_dot(cx))
                            .child(ui_text::text!("Needs you"))
                    })
                    .child(row.status.clone()),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| {
                    this.open_target(target.clone(), window, cx)
                }),
            )
            .into_any_element()
    }
}

fn recently_closed(workspace: &Entity<workspace::Workspace>, now: i64, cx: &mut App) -> Vec<Row> {
    let store = workspace.update(cx, |workspace, cx| store_for(workspace, cx));
    let roots = chat_roots(workspace.read(cx).project(), cx);
    let open = crate::chats::open_chat_ids(workspace.read(cx), cx);
    store
        .read(cx)
        .sessions_in(&roots, cx)
        .into_iter()
        .filter(|session| session.started && !session.side_chat && !open.contains(&session.id))
        .take(RECENTLY_CLOSED)
        .map(|session| Row {
            logo: model::provider_logo(&session.kind, cx),
            title: session.title,
            status: format_time_ago(session.updated_at, now).into(),
            needs_you: session.needs_input,
            current: false,
            target: Target::Closed(session.id),
        })
        .collect()
}

fn section(label: SharedString, cx: &App) -> impl IntoElement {
    div()
        .px(px(8.))
        .pt(px(8.))
        .pb(px(4.))
        .text_size(ui(11.))
        .text_color(text_faint(cx))
        .child(label)
}

impl EventEmitter<DismissEvent> for ChatList {}

impl Focusable for ChatList {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl Render for ChatList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.matching(&self.open, cx);
        let closed = self.matching(&self.closed, cx);
        let history_index = open.len() + closed.len();
        let history = Row {
            target: Target::History,
            logo: IconName::HistoryRerun,
            title: ui_text::text!("See all history"),
            status: SharedString::default(),
            needs_you: false,
            current: false,
        };
        popover_card(cx)
            .key_context("menu")
            .w(px(LIST_WIDTH))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select(-1, cx)))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                if let Some(target) = this.targets(cx).get(this.selected).cloned() {
                    this.open_target(target, window, cx);
                }
            }))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .child(
                h_flex()
                    .h(px(32.))
                    .px(px(8.))
                    .gap(px(8.))
                    .child(
                        Icon::new(IconName::MagnifyingGlass)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1().min_w_0().child(self.search.clone())),
            )
            .child(separator(cx))
            .child(
                v_flex()
                    .id("orbit-chat-list-rows")
                    .max_h(px(LIST_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .when(!open.is_empty(), |this| {
                        this.child(section(ui_text::text!("Open"), cx))
                    })
                    .children(
                        open.iter()
                            .enumerate()
                            .map(|(index, row)| self.render_row(row, index, cx)),
                    )
                    .when(!closed.is_empty(), |this| {
                        this.child(section(ui_text::text!("Recently closed"), cx))
                    })
                    .children(
                        closed
                            .iter()
                            .enumerate()
                            .map(|(index, row)| self.render_row(row, open.len() + index, cx)),
                    ),
            )
            .child(separator(cx))
            .child(self.render_row(&history, history_index, cx))
    }
}

fn separator(cx: &App) -> impl IntoElement {
    div().h(px(1.)).mx(px(-4.)).my(px(2.)).bg(hairline(1., cx))
}
