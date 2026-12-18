use gpui::{
    Action, App, ClickEvent, Context, DismissEvent, Entity, EventEmitter, Focusable,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Task,
    Window, div, prelude::*,
    px,
};
use moon_actions::moon_bar::{MoonBarMode, Toggle as ToggleMoonBar};
use theme::ActiveTheme;
use ui::{
    HighlightedLabel, Icon, IconSize, Label, LabelCommon, MoonElevationLevel, prelude::*,
};
use util::ResultExt;
use workspace::{ModalView, Workspace};

use crate::{
    ASK_TRAILING_ID, TogglePreview, ask_mode_available, confirmation_action, fallback_ask_item,
    parse_moon_bar_input, provider_for_mode, trailing_ask_item, ShownItems,
};
use crate::providers::files_placeholder;

pub fn handle_toggle(
    action: &ToggleMoonBar,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(bar) = workspace.active_modal::<MoonBar>(cx) {
        match action.mode.clone() {
            None => {
                workspace.hide_modal(window, cx);
            }
            Some(mode) => {
                bar.update(cx, |bar, cx| bar.set_mode(mode, window, cx));
            }
        }
        return;
    }
    let mode = action.mode.clone();
    workspace.toggle_modal(window, cx, |window, cx| MoonBar::new(mode, window, cx));
}

pub struct MoonBar {
    editor: Entity<editor::Editor>,
    shown: ShownItems,
    pending: Option<u64>,
    query_task: Task<()>,
    selected: usize,
    preview: bool,
    mode: MoonBarMode,
    confirm_when_ready: Option<workspace_spi::ConfirmKind>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl MoonBar {
    pub fn new(
        mode: Option<MoonBarMode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mode = mode.unwrap_or(MoonBarMode::Files);
        let editor = cx.new(|cx| editor::Editor::single_line(window, cx));
        // `new` runs inside the workspace update that opens the bar. The Files
        // placeholder reads that workspace, so keep the first text local.
        let placeholder = plain_placeholder(&mode);
        editor.update(cx, |editor, cx| {
            editor.set_placeholder_text(&placeholder, window, cx);
        });
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |_this, _, event, window, cx| {
                if matches!(event, editor::EditorEvent::BufferEdited) {
                    cx.defer_in(window, |this, window, cx| this.schedule_query(window, cx));
                }
            },
        );
        let initial = mode.prefix().unwrap_or("").to_string();
        // `set_text("")` is not an edit when the buffer is already empty, so
        // opening Files never emits BufferEdited. Schedule after the text is set.
        cx.defer_in(window, move |this, window, cx| {
            this.editor.update(cx, |editor, cx| {
                editor.set_text(initial, window, cx);
            });
            this.schedule_query(window, cx);
        });
        Self {
            editor,
            shown: ShownItems::default(),
            pending: None,
            query_task: Task::ready(()),
            selected: 0,
            preview: false,
            mode,
            confirm_when_ready: None,
            _subscriptions: vec![subscription],
        }
    }

    fn set_mode(&mut self, mode: MoonBarMode, window: &mut Window, cx: &mut Context<Self>) {
        let text = mode.prefix().unwrap_or("").to_string();
        self.editor.update(cx, |editor, cx| {
            editor.set_text(text, window, cx);
        });
        // Same empty-edit gap as open: switching back to Files while the
        // buffer is already "" does not emit BufferEdited. Defer so the query
        // does not read the workspace that is still handling Toggle.
        cx.defer_in(window, |this, window, cx| this.schedule_query(window, cx));
    }

    fn schedule_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.editor.read(cx).text(cx);
        let (mode, query) = parse_moon_bar_input(&raw);
        self.mode = mode.clone();
        let placeholder = placeholder_for(&self.mode, window, cx);
        self.editor.update(cx, |editor, cx| {
            editor.set_placeholder_text(&placeholder, window, cx);
        });
        let generation = self.shown.begin_refresh();
        self.pending = Some(generation);
        self.confirm_when_ready = None;

        if matches!(mode, MoonBarMode::Ask)
            && let Some(item) = fallback_ask_item(cx)
        {
            self.finish_query(generation, vec![item], window, cx);
            return;
        }

        let Some(provider) = provider_for_mode(&mode, cx) else {
            self.finish_query(generation, Vec::new(), window, cx);
            return;
        };
        let moon_query = workspace_spi::MoonBarQuery {
            text: query.into(),
            selection: None,
            active_path: active_path(window, cx),
        };
        let task = provider.query(moon_query, window, cx);
        self.query_task = cx.spawn_in(window, async move |this, cx| {
            let items = task.await;
            this.update_in(cx, |this, window, cx| {
                this.finish_query(generation, items, window, cx);
            })
            .log_err();
        });
    }

    fn finish_query(
        &mut self,
        generation: u64,
        mut items: Vec<workspace_spi::MoonBarItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // V-CMP-06: Ask row always last under Files results (Agents on → ask; off → setup CTA).
        if matches!(self.mode, MoonBarMode::Files) {
            let query = {
                let raw = self.editor.read(cx).text(cx);
                parse_moon_bar_input(&raw).1
            };
            if let Some(ask_row) = trailing_ask_item(&query, cx) {
                items.retain(|item| {
                    item.id.as_ref() != ASK_TRAILING_ID && item.id.as_ref() != crate::ASK_SETUP_ID
                });
                items.push(ask_row);
            }
        }
        if !self.shown.apply(generation, items) {
            return;
        }
        let ready = self.pending == Some(generation);
        self.pending = None;
        self.selected = 0;
        if ready && let Some(kind) = self.confirm_when_ready.take() {
            self.confirm(kind, window, cx);
            return;
        }
        cx.notify();
    }

    fn confirm(
        &mut self,
        kind: workspace_spi::ConfirmKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending.is_some() {
            self.confirm_when_ready = Some(kind);
            return;
        }
        let Some(item_id) = self
            .shown
            .items()
            .get(self.selected)
            .map(|item| item.id.clone())
        else {
            return;
        };
        // Suggestion rows explain the next step. Enter should leave the bar open.
        if item_id.starts_with("note:") {
            return;
        }
        if let Some(action) = confirmation_action(&item_id) {
            cx.emit(DismissEvent);
            window.dispatch_action(action.boxed_clone(), cx);
            return;
        }
        if item_id == ASK_TRAILING_ID {
            let query = {
                let raw = self.editor.read(cx).text(cx);
                parse_moon_bar_input(&raw).1
            };
            let Some(provider) = provider_for_mode(&MoonBarMode::Ask, cx) else {
                return;
            };
            let item = workspace_spi::MoonBarItem::new("inline-ask", query);
            provider.confirm(&item, kind, window, cx);
            cx.emit(DismissEvent);
            return;
        }
        let mode = self.mode.clone();
        let Some(provider) = provider_for_mode(&mode, cx) else {
            return;
        };
        let Some(item) = self.take_selected() else {
            return;
        };
        provider.confirm(&item, kind, window, cx);
        cx.emit(DismissEvent);
    }

    fn take_selected(&mut self) -> Option<workspace_spi::MoonBarItem> {
        let selected = self.selected;
        let items = self.shown.items_mut();
        if selected >= items.len() {
            return None;
        }
        Some(items.swap_remove(selected))
    }

    fn select_previous(&mut self, _: &menu::SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected > 0 {
            self.selected -= 1;
            cx.notify();
        }
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let count = self.shown.items().len().min(ROW_LIMIT);
        if count > 0 && self.selected + 1 < count {
            self.selected += 1;
            cx.notify();
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm_primary(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm(workspace_spi::ConfirmKind::Primary, window, cx);
    }

    fn confirm_secondary(
        &mut self,
        _: &menu::SecondaryConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm(workspace_spi::ConfirmKind::Secondary, window, cx);
    }

    fn toggle_preview(&mut self, _: &TogglePreview, _: &mut Window, cx: &mut Context<Self>) {
        self.preview = !self.preview;
        cx.notify();
    }

    fn editor_cancel(&mut self, _: &editor::actions::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

const ROW_LIMIT: usize = 50;

fn plain_placeholder(mode: &MoonBarMode) -> String {
    match mode {
        MoonBarMode::Files => "Search files".to_string(),
        MoonBarMode::Commands => "Run a command".to_string(),
        MoonBarMode::Ask => "Ask an agent — ↩ edit here, ⌘↩ send to Orbit".to_string(),
        MoonBarMode::FileSymbols => "Search symbols in this file".to_string(),
        MoonBarMode::WorkspaceSymbols => "Search symbols in the workspace".to_string(),
        MoonBarMode::Text => "Search text".to_string(),
        MoonBarMode::Line => "Go to line".to_string(),
        MoonBarMode::Picker(name) => format!("Pick {name}"),
        _ => "Search".to_string(),
    }
}

fn placeholder_for(mode: &MoonBarMode, window: &Window, cx: &App) -> String {
    match mode {
        MoonBarMode::Files => files_placeholder(window, cx),
        _ => plain_placeholder(mode),
    }
}

fn active_path(window: &Window, cx: &App) -> Option<project::ProjectPath> {
    let editor = Workspace::for_window(window, cx)?
        .read(cx)
        .active_item(cx)?
        .act_as::<editor::Editor>(cx)?;
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    let file = buffer.read(cx).file()?.clone();
    Some(project::ProjectPath::from_file(file.as_ref(), cx))
}

fn mode_chip(mode: &MoonBarMode) -> String {
    match mode {
        MoonBarMode::Files => "Files".to_string(),
        MoonBarMode::Commands => ">".to_string(),
        MoonBarMode::FileSymbols => "@".to_string(),
        MoonBarMode::WorkspaceSymbols => "#".to_string(),
        MoonBarMode::Text => "%".to_string(),
        MoonBarMode::Line => ":".to_string(),
        MoonBarMode::Ask => "/".to_string(),
        MoonBarMode::Picker(name) => name.to_string(),
        _ => String::new(),
    }
}

impl Focusable for MoonBar {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.editor.read(cx).focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for MoonBar {}

impl ModalView for MoonBar {}

impl Render for MoonBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.shown.items().len().min(ROW_LIMIT);
        let query = {
            let raw = self.editor.read(cx).text(cx);
            parse_moon_bar_input(&raw).1
        };
        let show_preview = self.preview && window.viewport_size().width >= px(1280.);
        let ask = matches!(self.mode, MoonBarMode::Ask);
        let surface_elevated = cx.theme().moon().surface_elevated;
        let border_width = cx.theme().moon_tokens().border_width;
        let border_variant = cx.theme().colors().border_variant;
        let ask_border = cx.theme().colors().text_accent;
        let shadows = ui::moon_elevated_shadows(MoonElevationLevel::E3, cx);
        let footer_hint = if ask_mode_available(cx) {
            "> cmd · @ symbol · # workspace · % text · : line · / agent"
        } else {
            // I-16: when Agents is off, hide `/` from the chrome hint (setup CTA still appears on `/`).
            "> cmd · @ symbol · # workspace · % text · : line"
        };

        h_flex()
            .key_context("MoonBar")
            .w(px(640.))
            .max_h(px(480.))
            .rounded(px(14.))
            .bg(surface_elevated)
            .border(border_width)
            .border_color(if ask { ask_border } else { border_variant })
            .when(!shadows.is_empty(), |this| this.shadow(shadows))
            .overflow_hidden()
            .when(show_preview, |this| this.w(px(1040.)))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::editor_cancel))
            .on_action(cx.listener(Self::confirm_primary))
            .on_action(cx.listener(Self::confirm_secondary))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::toggle_preview))
            .child(
                v_flex()
                    .w(px(640.))
                    .max_h(px(480.))
                    .child(
                        h_flex()
                            .h(px(44.))
                            .px(px(14.))
                            .gap(px(10.))
                            .items_center()
                            .border_b(border_width)
                            .border_color(border_variant)
                            .child(Label::new(mode_chip(&self.mode)).color(ui::Color::Accent))
                            .child(div().flex_1().child(self.editor.clone())),
                    )
                    .child(self.render_rows(count, &query, cx))
                    .child(
                        div().px(px(14.)).py(px(8.)).child(
                            Label::new(footer_hint)
                                .color(ui::Color::Muted)
                                .size(ui::LabelSize::Small),
                        ),
                    ),
            )
            .when(show_preview, |this| {
                let detail = self
                    .shown
                    .items()
                    .get(self.selected)
                    .and_then(|item| item.detail.clone())
                    .unwrap_or_else(|| "No preview".into());
                this.child(
                    div()
                        .w(px(400.))
                        .h_full()
                        .border_l(border_width)
                        .border_color(border_variant)
                        .p_2()
                        .child(Label::new(detail).color(ui::Color::Muted)),
                )
            })
    }
}

impl MoonBar {
    #[cfg(test)]
    pub(crate) fn row_labels(&self) -> Vec<String> {
        self.shown
            .items()
            .iter()
            .map(|item| item.label.to_string())
            .collect()
    }

    fn render_rows(&self, count: usize, query: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        if count == 0 {
            let message = if self.pending.is_some() {
                String::new()
            } else if query.is_empty() {
                "No results".to_string()
            } else if matches!(self.mode, MoonBarMode::Files) {
                format!("No files match \"{query}\"")
            } else {
                format!("No matches for \"{query}\"")
            };
            return div()
                .px_2()
                .py_2()
                .child(Label::new(message).color(ui::Color::Muted))
                .into_any_element();
        }

        // Input 44 + footer ~32 leave ≤404px for results inside the 480 open chrome.
        let mut rows = v_flex()
            .id("moon-bar-rows")
            .max_h(px(404.))
            .overflow_y_scroll();
        let mut last_group: Option<SharedString> = None;
        for index in 0..count {
            let Some(item) = self.shown.items().get(index) else {
                continue;
            };
            let selected = index == self.selected;
            let highlights = item
                .label_highlights
                .iter()
                .map(|range| range.start)
                .collect::<Vec<_>>();
            let group = item.group.clone();
            let label = item.label.clone();
            let icon = item.icon;
            if group.as_ref() != last_group.as_ref() {
                if let Some(group_label) = group.clone() {
                    rows = rows.child(
                        div()
                            .px(px(14.))
                            .pt(px(8.))
                            .pb(px(4.))
                            .child(
                                Label::new(group_label.to_uppercase())
                                    .color(ui::Color::Muted)
                                    .size(ui::LabelSize::XSmall),
                            ),
                    );
                }
                last_group = group.clone();
            }
            rows = rows.child(
                h_flex()
                    .id(("moon-bar-row", index))
                    .h(px(32.))
                    .px(px(14.))
                    .gap(px(10.))
                    .items_center()
                    .when(selected, |row| {
                        row.bg(cx.theme().colors().ghost_element_selected)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.selected = index;
                        this.confirm(workspace_spi::ConfirmKind::Primary, window, cx);
                    }))
                    .children(icon.map(|icon| {
                        Icon::new(icon)
                            .size(IconSize::Small)
                            .color(ui::Color::Muted)
                    }))
                    .child(HighlightedLabel::new(label, highlights).size(ui::LabelSize::Default))
                    .children(item.detail.clone().map(|detail| {
                        Label::new(detail)
                            .color(ui::Color::Muted)
                            .size(ui::LabelSize::Small)
                    })),
            );
        }
        rows.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use gpui::{App, Task, TestAppContext, Window};
    use moon_actions::moon_bar::MoonBarMode;
    use serde_json::json;
    use util::path;
    use workspace_spi::{ConfirmKind, MoonBarItem, MoonBarProvider, MoonBarQuery};

    use super::*;

    fn init_workspace(cx: &mut TestAppContext) -> Arc<workspace::AppState> {
        cx.update(|cx| {
            let state = workspace::AppState::test(cx);
            editor::init(cx);
            crate::init(cx);
            state
        })
    }

    fn open_mode(
        workspace: &gpui::Entity<workspace::Workspace>,
        mode: MoonBarMode,
        cx: &mut gpui::VisualTestContext,
    ) {
        workspace.update_in(cx, |workspace, window, cx| {
            handle_toggle(
                &moon_actions::moon_bar::Toggle { mode: Some(mode) },
                workspace,
                window,
                cx,
            );
        });
        cx.run_until_parked();
    }

    fn bar_labels(
        workspace: &gpui::Entity<workspace::Workspace>,
        cx: &gpui::VisualTestContext,
    ) -> Vec<String> {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<MoonBar>(cx)
                .expect("moon bar is open")
                .read(cx)
                .row_labels()
        })
    }

    struct ScriptedFiles {
        labels: Rc<RefCell<Vec<String>>>,
        queries: Rc<std::cell::Cell<usize>>,
    }

    impl MoonBarProvider for ScriptedFiles {
        fn mode(&self) -> MoonBarMode {
            MoonBarMode::Files
        }

        fn placeholder(&self) -> gpui::SharedString {
            "files".into()
        }

        fn query(
            &self,
            _query: MoonBarQuery,
            _window: &mut Window,
            _cx: &mut App,
        ) -> Task<Vec<MoonBarItem>> {
            self.queries.set(self.queries.get() + 1);
            let items = self
                .labels
                .borrow()
                .iter()
                .map(|label| MoonBarItem::new(format!("file:{label}"), label.clone()))
                .collect();
            Task::ready(items)
        }

        fn confirm(
            &self,
            _item: &MoonBarItem,
            _kind: ConfirmKind,
            _window: &mut Window,
            _cx: &mut App,
        ) {
        }
    }

    #[gpui::test]
    async fn opening_files_lists_project_files_before_typing(cx: &mut TestAppContext) {
        let app_state = init_workspace(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/root"), json!({ "notes.md": "hello" }))
            .await;
        let project = project::Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
        let (multi, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project, window, cx)
        });
        let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
        open_mode(&workspace, MoonBarMode::Files, cx);
        let labels = bar_labels(&workspace, cx);
        assert!(
            !labels.is_empty(),
            "opening Files before typing showed no rows"
        );
        assert_ne!(labels[0], "No results");
        assert!(
            labels.iter().any(|label| label.contains("notes.md")),
            "{labels:?}"
        );
    }

    #[gpui::test]
    async fn set_mode_files_queries_when_the_text_is_already_empty(cx: &mut TestAppContext) {
        let app_state = init_workspace(cx);
        let labels = Rc::new(RefCell::new(vec!["first".to_string()]));
        let queries = Rc::new(std::cell::Cell::new(0usize));
        let mut scope = cx.update({
            let labels = labels.clone();
            let queries = queries.clone();
            |cx| {
                let mut scope = moon_kernel::EffectScope::default();
                workspace_spi::register_moon_bar_provider(
                    &mut scope,
                    cx,
                    Rc::new(ScriptedFiles { labels, queries }),
                );
                scope
            }
        });
        let project = project::Project::test(app_state.fs.clone(), [], cx).await;
        let (multi, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project, window, cx)
        });
        let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
        open_mode(&workspace, MoonBarMode::Files, cx);
        assert_eq!(queries.get(), 1);
        assert_eq!(bar_labels(&workspace, cx), vec!["first".to_string()]);

        labels.borrow_mut().clear();
        labels.borrow_mut().push("second".into());
        let bar = workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<MoonBar>(cx).expect("moon bar")
        });
        bar.update_in(cx, |bar, window, cx| {
            bar.set_mode(MoonBarMode::Files, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(queries.get(), 2, "set_mode(Files) on empty text did not query");
        assert_eq!(bar_labels(&workspace, cx), vec!["second".to_string()]);
        cx.cx.update(|app_cx| scope.dispose(app_cx));
    }

    #[gpui::test]
    async fn enter_on_a_note_row_leaves_the_bar_open(cx: &mut TestAppContext) {
        let app_state = init_workspace(cx);
        let project = project::Project::test(app_state.fs.clone(), [], cx).await;
        let (multi, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project, window, cx)
        });
        let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
        open_mode(&workspace, MoonBarMode::FileSymbols, cx);
        assert_eq!(
            bar_labels(&workspace, cx),
            vec!["Open a file to search its symbols".to_string()]
        );
        let bar = workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<MoonBar>(cx).expect("moon bar")
        });
        bar.update_in(cx, |bar, window, cx| {
            bar.confirm_primary(&menu::Confirm, window, cx);
        });
        cx.run_until_parked();
        let still_open = workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<MoonBar>(cx).is_some()
        });
        assert!(still_open, "Enter on a suggestion row closed the bar");
    }
}
