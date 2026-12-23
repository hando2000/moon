use std::sync::Arc;

use editor::{Editor, EditorEvent};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement, Render, Styled, Subscription, Task, Window, px,
};
use project::search::SearchQuery;
use ui::{IconButton, IconName, prelude::*};
use util::ResultExt as _;
use workspace::searchable::{SearchToken, SearchableItem as _};

use crate::{
    ChatView,
    chat_style::{text_faint, ui},
    chat_view::ChatMatch,
};

/// The search inside a chat that is being read, filled in with what the history was searched for.
pub(super) struct FindBar {
    chat: Entity<ChatView>,
    editor: Entity<Editor>,
    matches: Vec<ChatMatch>,
    active: usize,
    /// The message to start from, until its match is shown.
    landing: Option<usize>,
    _search: Task<()>,
    _subscription: Subscription,
}

impl EventEmitter<DismissEvent> for FindBar {}

impl FindBar {
    pub fn new(
        chat: Entity<ChatView>,
        query: String,
        entry: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&ui_text::text!("Find in this chat"), window, cx);
            editor.set_text(query, window, cx);
            editor
        });
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |this, _, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.search(window, cx);
                }
            },
        );
        let mut this = Self {
            chat,
            editor,
            matches: Vec::new(),
            active: 0,
            landing: entry,
            _search: Task::ready(()),
            _subscription: subscription,
        };
        this.search(window, cx);
        this
    }

    pub fn search_for(
        &mut self,
        query: String,
        entry: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.landing = entry;
        if self.editor.read(cx).text(cx) == query {
            self.search(window, cx);
        } else {
            self.editor
                .update(cx, |editor, cx| editor.set_text(query, window, cx));
        }
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._search = Task::ready(());
        self.chat
            .update(cx, |chat, cx| chat.clear_matches(window, cx));
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text(cx);
        let query = (!text.trim().is_empty())
            .then(|| {
                SearchQuery::text(
                    text.trim(),
                    false,
                    false,
                    false,
                    Default::default(),
                    Default::default(),
                    false,
                    None,
                )
                .log_err()
            })
            .flatten();
        let Some(query) = query else {
            self.matches.clear();
            self.clear(window, cx);
            cx.notify();
            return;
        };
        let finding = self.chat.update(cx, |chat, cx| {
            chat.find_matches(Arc::new(query), window, cx)
        });
        self._search = cx.spawn_in(window, async move |this, cx| {
            let matches = finding.await;
            this.update_in(cx, |this, window, cx| {
                this.active = this
                    .landing
                    .take()
                    .and_then(|entry| matches.iter().position(|found| found.entry() >= entry))
                    .unwrap_or(0);
                this.matches = matches;
                this.show_active(window, cx);
            })
            .log_err();
        });
    }

    fn show_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active;
        let matches = &self.matches;
        self.chat.update(cx, |chat, cx| {
            chat.update_matches(
                matches,
                (!matches.is_empty()).then_some(active),
                SearchToken::default(),
                window,
                cx,
            );
            chat.activate_match(active, matches, SearchToken::default(), window, cx);
        });
        cx.notify();
    }

    fn step(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.matches.len() as isize;
        if count == 0 {
            return;
        }
        self.active = (self.active as isize + step).rem_euclid(count) as usize;
        self.show_active(window, cx);
    }
}

impl Focusable for FindBar {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for FindBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let status = if self.editor.read(cx).text(cx).trim().is_empty() {
            None
        } else if self.matches.is_empty() {
            Some(ui_text::text!("No matches"))
        } else {
            Some(ui_text::text!(
                "{current} of {count}",
                current = self.active + 1,
                count = self.matches.len()
            ))
        };
        let button = |id: &'static str, icon| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .icon_color(Color::Muted)
        };
        h_flex()
            .key_context("menu")
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.step(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, window, cx| this.step(1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, window, cx| this.step(-1, window, cx)),
            )
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .flex_none()
            .h(px(38.))
            .px(px(12.))
            .gap(px(8.))
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(div().flex_1().min_w_0().child(self.editor.clone()))
            .children(status.map(|status| {
                div()
                    .flex_none()
                    .text_size(ui(12.))
                    .text_color(text_faint(cx))
                    .child(status)
            }))
            .child(
                button("chat-find-previous", IconName::ChevronUp)
                    .aria_label(ui_text::text!("Previous match"))
                    .on_click(cx.listener(|this, _, window, cx| this.step(-1, window, cx))),
            )
            .child(
                button("chat-find-next", IconName::ChevronDown)
                    .aria_label(ui_text::text!("Next match"))
                    .on_click(cx.listener(|this, _, window, cx| this.step(1, window, cx))),
            )
            .child(
                button("chat-find-close", IconName::Close)
                    .aria_label(ui_text::text!("Close search"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
            )
    }
}
