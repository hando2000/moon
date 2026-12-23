use editor::Editor;
use gpui::{
    Anchor, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    IntoElement, Render, Role, SharedString, Subscription, Window, div, px,
};
use language::Buffer;
use moon_actions::code_graph::OpenCodeGraph;
use project::{LspStoreEvent, Project};
use settings::Settings as _;
use ui::{Button, ButtonSize, ButtonStyle, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use workspace::{HideStatusItem, StatusBarSettings, StatusItemView, item::ItemHandle};

use crate::relations::{ServerState, server_state};

/// Says in the status bar whether the code in the active editor can be looked up by symbol.
pub struct SymbolsStatus {
    project: Entity<Project>,
    editor: Option<Entity<Editor>>,
    pub(crate) menu: PopoverMenuHandle<SymbolsPopover>,
    _editor_events: Option<Subscription>,
    _server_events: Subscription,
}

impl SymbolsStatus {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let server_events = cx.subscribe(&project.read(cx).lsp_store(), |_, _, event, cx| {
            if changes_servers(event) {
                cx.notify();
            }
        });
        Self {
            project,
            editor: None,
            menu: PopoverMenuHandle::default(),
            _editor_events: None,
            _server_events: server_events,
        }
    }

    pub(crate) fn shown(&self, cx: &App) -> bool {
        StatusBarSettings::get_global(cx).symbols_button && self.buffer(cx).is_some()
    }

    fn buffer(&self, cx: &App) -> Option<Entity<Buffer>> {
        let buffer = self.editor.as_ref()?.read(cx).active_buffer(cx)?;
        let has_code = buffer.read(cx).language().is_some() && buffer.read(cx).file().is_some();
        has_code.then_some(buffer)
    }
}

fn changes_servers(event: &LspStoreEvent) -> bool {
    matches!(
        event,
        LspStoreEvent::LanguageServerAdded(..)
            | LspStoreEvent::LanguageServerRemoved(..)
            | LspStoreEvent::LanguageServerUpdate { .. }
    )
}

/// The mark, its color and the word for the server's state.
fn state_text(state: &ServerState) -> (&'static str, Color, SharedString) {
    match state {
        ServerState::Missing => ("–", Color::Muted, ui_text::text!("No language server")),
        ServerState::Starting(_) => ("◌", Color::Muted, ui_text::text!("Starting")),
        ServerState::Working(_) => ("◌", Color::Muted, ui_text::text!("Reading the project")),
        ServerState::Ready(_) => ("✓", Color::Success, ui_text::text!("Ready")),
    }
}

impl Render for SymbolsStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(buffer) = self.buffer(cx).filter(|_| self.shown(cx)) else {
            return div().hidden();
        };
        let state = server_state(&self.project, &buffer, cx);
        let (mark, _, word) = state_text(&state);
        let project = self.project.clone();
        div().child(
            PopoverMenu::new("symbols-status")
                .menu(move |window, cx| {
                    let popover =
                        cx.new(|cx| SymbolsPopover::new(project.clone(), buffer.clone(), cx));
                    window.focus(&popover.focus_handle(cx), cx);
                    Some(popover)
                })
                .anchor(Anchor::BottomRight)
                .with_handle(self.menu.clone())
                .trigger_with_tooltip(
                    Button::new(
                        "symbols-status-button",
                        ui_text::text!("{mark} Symbols", mark = mark),
                    )
                    .label_size(LabelSize::Small)
                    .tab_index(0isize)
                    .aria_label(ui_text::text!("Symbols: {state}", state = word)),
                    move |_, cx| {
                        Tooltip::simple(ui_text::text!("Symbols: {state}", state = word), cx)
                    },
                ),
        )
    }
}

impl StatusItemView for SymbolsStatus {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor = active_pane_item.and_then(|item| item.downcast::<Editor>());
        // The language of a file is found after its editor opens.
        self._editor_events = self
            .editor
            .as_ref()
            .map(|editor| cx.observe(editor, |_, _, cx| cx.notify()));
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings.status_bar.get_or_insert_default().symbols_button = Some(false);
        }))
    }
}

pub struct SymbolsPopover {
    project: Entity<Project>,
    buffer: Entity<Buffer>,
    focus_handle: FocusHandle,
    _server_events: Subscription,
}

impl SymbolsPopover {
    pub fn new(project: Entity<Project>, buffer: Entity<Buffer>, cx: &mut Context<Self>) -> Self {
        let server_events = cx.subscribe(&project.read(cx).lsp_store(), |_, _, event, cx| {
            if changes_servers(event) {
                cx.notify();
            }
        });
        Self {
            project,
            buffer,
            focus_handle: cx.focus_handle(),
            _server_events: server_events,
        }
    }

    fn restart_server(&mut self, cx: &mut Context<Self>) {
        let buffer = self.buffer.clone();
        self.project.update(cx, |project, cx| {
            project.restart_language_servers_for_buffers(vec![buffer], Default::default(), true, cx)
        });
        cx.notify();
    }
}

pub(crate) fn server_line(state: &ServerState) -> SharedString {
    match state {
        ServerState::Missing => ui_text::text!("none"),
        ServerState::Starting(name) => ui_text::text!("{name} · starting", name = name),
        ServerState::Working(name) => ui_text::text!("{name} · reading", name = name),
        ServerState::Ready(name) => ui_text::text!("{name} · ready", name = name),
    }
}

impl EventEmitter<DismissEvent> for SymbolsPopover {}

impl Focusable for SymbolsPopover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SymbolsPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = server_state(&self.project, &self.buffer, cx);
        let (mark, color, word) = state_text(&state);
        let colors = cx.theme().colors();
        let rows = [
            (ui_text::text!("Language server"), server_line(&state)),
            (ui_text::text!("Outlines"), ui_text::text!("read on demand")),
            (
                ui_text::text!("Unsaved buffers"),
                ui_text::text!("included"),
            ),
            (ui_text::text!("Repository index"), ui_text::text!("none")),
        ]
        .into_iter()
        .map(|(key, value)| {
            h_flex()
                .justify_between()
                .gap(px(8.0))
                .text_size(px(12.0))
                .line_height(px(18.0))
                .child(div().flex_none().text_color(colors.text_muted).child(key))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_buffer(cx)
                        .text_color(colors.text)
                        .child(value),
                )
        });
        v_flex()
            .id("symbols-popover")
            .role(Role::Dialog)
            .aria_label(ui_text::text!("Symbols"))
            .key_context("SymbolsPopover")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .w(px(320.0))
            .px(px(16.0))
            .py(px(14.0))
            .gap(px(12.0))
            .elevation_2(cx)
            .text_size(px(13.0))
            .line_height(px(20.0))
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(ui_text::text!("Symbols")),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color.color(cx))
                            .child(format!("{mark} {word}")),
                    ),
            )
            .child(v_flex().gap(px(4.0)).children(rows))
            .child(
                div()
                    .text_size(px(11.0))
                    .line_height(px(16.0))
                    .text_color(colors.text_placeholder)
                    .child(ui_text::text!(
                        "Moon looks up the enclosing symbol when a tool result needs it. There is no index to build or keep fresh. If a lookup fails, the result is sent unchanged."
                    )),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(px(8.0))
                    .when(state != ServerState::Missing, |buttons| {
                        buttons.child(
                            Button::new(
                                "symbols-restart",
                                ui_text::text!("Restart language server"),
                            )
                            .style(ButtonStyle::Secondary)
                            .size(ButtonSize::Compact)
                            .label_size(LabelSize::Small)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, _, cx| this.restart_server(cx))),
                        )
                    })
                    .child(
                        Button::new("symbols-code-graph", ui_text::text!("Show code graph"))
                            .style(ButtonStyle::Secondary)
                            .size(ButtonSize::Compact)
                            .label_size(LabelSize::Small)
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, window, cx| {
                                cx.emit(DismissEvent);
                                window.dispatch_action(Box::new(OpenCodeGraph), cx);
                            })),
                    ),
            )
    }
}
