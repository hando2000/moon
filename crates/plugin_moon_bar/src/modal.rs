use std::time::{Duration, Instant};

use gpui::{
    Action, AnyElement, App, ClickEvent, Context, DismissEvent, Div, Entity, EventEmitter,
    Focusable, FontWeight, HighlightStyle, InteractiveElement, IntoElement, ParentElement, Render,
    Stateful, StatefulInteractiveElement, Styled, StyledText, Task, Window, div, prelude::*, px,
};
use moon_actions::moon_bar::{MoonBarMode, Toggle as ToggleMoonBar};
use theme::ActiveTheme;
use ui::{
    AgentAvatar, AgentAvatarSize, Icon, IconSize, Kbd, Label, LabelCommon, MoonDuration,
    MoonElevationLevel, prelude::*,
};
use util::ResultExt;
use workspace::{ModalView, Workspace};
use workspace_spi::{ConfirmKind, MoonBarItem, MoonBarQuery};

use crate::{
    ASK_SETUP_ID, ASK_TRAILING_ID, ShownItems, TogglePreview, ask_mode_available,
    confirmation_action, fallback_ask_item, parse_moon_bar_input, provider_for_mode,
    trailing_ask_item,
};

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

pub(crate) const BAR_WIDTH: f32 = 640.;
const BAR_MAX_HEIGHT: f32 = 480.;
const INPUT_HEIGHT: f32 = 44.;
const ROW_HEIGHT: f32 = 32.;
const ROW_LIMIT: usize = 50;
pub(crate) const FOOTER_HINTS: [&str; 4] =
    ["↑↓ navigate", "↵ open", "⌘↵ open in split", "esc close"];
const PREFIX_HINT: &str = "> cmd · @ symbol · # workspace · % text · : line · / agent";
// I-16: when Agents is off, `/` is left out of the hint (the setup CTA still appears on `/`).
const PREFIX_HINT_WITHOUT_AGENT: &str = "> cmd · @ symbol · # workspace · % text · : line";

pub(crate) const ROW_STAGGER: Duration = Duration::from_millis(24);
pub(crate) const STAGGER_ROW_LIMIT: usize = 6;
const OPEN_OFFSET: f32 = -4.;

/// One frame of the open motion: how opaque the element is and how far above
/// its resting place it sits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MotionSample {
    pub opacity: f32,
    pub offset_y: f32,
}

/// The bar opening: 160ms moon-ease from y −4 and transparent. Reduce Motion
/// swaps it for a 120ms crossfade. `None` once settled.
pub(crate) fn sample_open(elapsed: Duration, reduce_motion: bool) -> Option<MotionSample> {
    if reduce_motion {
        let duration = MoonDuration::REDUCED_CROSSFADE;
        if elapsed >= duration {
            return None;
        }
        return Some(MotionSample {
            opacity: elapsed.as_secs_f32() / duration.as_secs_f32(),
            offset_y: 0.,
        });
    }
    let duration = MoonDuration::SWIFT;
    if elapsed >= duration {
        return None;
    }
    let progress = ui::moon_ease_progress(elapsed, duration);
    Some(MotionSample {
        opacity: progress,
        offset_y: OPEN_OFFSET * (1. - progress),
    })
}

/// A result row on first open: each of the first six rows starts 24ms after
/// the one above; later rows arrive with the sixth. No stagger under Reduce Motion.
pub(crate) fn sample_row(
    index: usize,
    elapsed: Duration,
    reduce_motion: bool,
) -> Option<MotionSample> {
    if reduce_motion {
        return None;
    }
    let delay = ROW_STAGGER * index.min(STAGGER_ROW_LIMIT - 1) as u32;
    if elapsed < delay {
        return Some(MotionSample {
            opacity: 0.,
            offset_y: OPEN_OFFSET,
        });
    }
    sample_open(elapsed - delay, false)
}

fn stagger_duration() -> Duration {
    ROW_STAGGER * (STAGGER_ROW_LIMIT - 1) as u32 + MoonDuration::SWIFT
}

/// The lowercase pill at the left of the input, named like the prefix hint.
pub(crate) fn mode_chip(mode: &MoonBarMode) -> SharedString {
    match mode {
        MoonBarMode::Files => "files".into(),
        MoonBarMode::Commands => "cmd".into(),
        MoonBarMode::FileSymbols => "symbol".into(),
        MoonBarMode::WorkspaceSymbols => "workspace".into(),
        MoonBarMode::Text => "text".into(),
        MoonBarMode::Line => "line".into(),
        MoonBarMode::Ask => "agent".into(),
        MoonBarMode::Picker(name) => name.clone(),
        _ => "search".into(),
    }
}

pub(crate) fn placeholder(mode: &MoonBarMode) -> String {
    match mode {
        MoonBarMode::Files => "Search files, commands, symbols…".to_string(),
        MoonBarMode::Commands => "Run a command".to_string(),
        MoonBarMode::Ask => "Ask an agent".to_string(),
        MoonBarMode::FileSymbols => "Search symbols in this file".to_string(),
        MoonBarMode::WorkspaceSymbols => "Search symbols in the workspace".to_string(),
        MoonBarMode::Text => "Search text".to_string(),
        MoonBarMode::Line => "Go to line".to_string(),
        MoonBarMode::Picker(name) => format!("Pick {name}"),
        _ => "Search".to_string(),
    }
}

pub(crate) fn empty_message(mode: &MoonBarMode, query: &str, pending: bool) -> String {
    if pending {
        String::new()
    } else if query.is_empty() {
        "No results".to_string()
    } else if matches!(mode, MoonBarMode::Files) {
        format!("No files match \"{query}\"")
    } else {
        format!("No matches for \"{query}\"")
    }
}

fn merged_ranges(ranges: &[std::ops::Range<usize>]) -> Vec<std::ops::Range<usize>> {
    let mut sorted = ranges.to_vec();
    sorted.sort_by_key(|range| range.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
    for range in sorted {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// The surface every Moon Bar state sits on: 640 wide, radius xl, elevation 3.
pub(crate) fn bar_chrome(ask_mode: bool, motion: Option<MotionSample>, cx: &App) -> Div {
    let shadows = ui::moon_elevated_shadows(MoonElevationLevel::E3, cx);
    div()
        .flex()
        .flex_row()
        .w(px(BAR_WIDTH))
        .max_h(px(BAR_MAX_HEIGHT))
        .rounded(px(14.))
        .bg(cx.theme().moon().surface_elevated)
        .when(ask_mode, |this| {
            this.border(cx.theme().moon_tokens().border_width)
                .border_color(cx.theme().colors().text_accent)
        })
        .when(!shadows.is_empty(), |this| this.shadow(shadows))
        .overflow_hidden()
        .when_some(motion, |this, motion| {
            this.relative()
                .top(px(motion.offset_y))
                .opacity(motion.opacity)
        })
}

/// The 640-wide column: 44px input row, results, footer hints.
pub(crate) fn bar_column(
    mode: &MoonBarMode,
    input: AnyElement,
    ask_available: bool,
    body: AnyElement,
    cx: &App,
) -> Div {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let border_width = cx.theme().moon_tokens().border_width;
    let hint = if ask_available {
        PREFIX_HINT
    } else {
        PREFIX_HINT_WITHOUT_AGENT
    };
    v_flex()
        .w(px(BAR_WIDTH))
        .max_h(px(BAR_MAX_HEIGHT))
        .child(
            h_flex()
                .flex_none()
                .h(px(INPUT_HEIGHT))
                .px(px(14.))
                .gap(px(10.))
                .items_center()
                .border_b(border_width)
                .border_color(colors.border_variant)
                .child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .bg(moon.accent_human_subtle)
                        .text_color(moon.accent_human_text)
                        .font_family(SharedString::new_static("Geist Mono"))
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .child(mode_chip(mode)),
                )
                .child(div().flex_1().min_w_0().text_size(px(14.)).child(input))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(colors.text_placeholder)
                        .whitespace_nowrap()
                        .child(hint),
                ),
        )
        .child(body)
        .child(
            h_flex()
                .flex_none()
                .gap(px(14.))
                .px(px(14.))
                .py(px(8.))
                .border_t(border_width)
                .border_color(colors.border_variant)
                .text_size(px(11.))
                .line_height(px(16.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text_placeholder)
                .children(FOOTER_HINTS.iter().map(|hint| div().child(*hint))),
        )
}

fn group_title(title: &SharedString, motion: Option<MotionSample>, cx: &App) -> AnyElement {
    div()
        .flex_none()
        .px(px(14.))
        .pt(px(8.))
        .pb(px(4.))
        .when_some(motion, |this, motion| {
            this.relative()
                .top(px(motion.offset_y))
                .opacity(motion.opacity)
        })
        .child(ui::overline_label(
            title.clone(),
            cx.theme().colors().text_placeholder,
        ))
        .into_any_element()
}

/// One 32px result row. The whole label is one text run so a match never
/// splits the word it sits in.
pub(crate) fn render_row(
    index: usize,
    item: &MoonBarItem,
    selected: bool,
    motion: Option<MotionSample>,
    cx: &App,
) -> Stateful<Div> {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let is_ask = item.id.as_ref() == ASK_TRAILING_ID;
    let highlight = if is_ask {
        HighlightStyle {
            color: Some(colors.text),
            ..Default::default()
        }
    } else {
        HighlightStyle {
            color: Some(moon.accent_human_text),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        }
    };
    let highlights: Vec<_> = merged_ranges(&item.label_highlights)
        .into_iter()
        .filter(|range| {
            range.end <= item.label.len()
                && item.label.is_char_boundary(range.start)
                && item.label.is_char_boundary(range.end)
        })
        .map(|range| (range, highlight))
        .collect();
    let leading = item.icon.map(|icon| {
        if is_ask {
            AgentAvatar::new(("moon-bar-ask-agent", index), "Agent")
                .provider_icon(icon)
                .size(AgentAvatarSize::Custom(px(18.)))
                .into_any_element()
        } else {
            Icon::new(icon)
                .size(IconSize::Small)
                .color(ui::Color::Muted)
                .into_any_element()
        }
    });
    h_flex()
        .id(("moon-bar-row", index))
        .flex_none()
        .h(px(ROW_HEIGHT))
        .px(px(14.))
        .gap(px(10.))
        .items_center()
        .text_size(px(13.))
        .text_color(if selected {
            colors.text
        } else {
            colors.text_muted
        })
        .when(selected, |row| row.bg(colors.ghost_element_selected))
        .when_some(motion, |row, motion| {
            row.relative()
                .top(px(motion.offset_y))
                .opacity(motion.opacity)
        })
        .children(leading)
        .child(
            div()
                .flex_shrink(1.)
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(StyledText::new(item.label.clone()).with_highlights(highlights)),
        )
        .children(item.detail.clone().map(|detail| {
            div()
                .flex_shrink(1.)
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12.))
                .text_color(colors.text_placeholder)
                .child(detail)
        }))
        .when(selected || is_ask, |row| {
            row.child(div().flex_1()).child(Kbd::new("↵"))
        })
}

/// Result rows with a group title wherever the group changes.
pub(crate) fn render_row_list(
    items: &[MoonBarItem],
    selected: usize,
    row_motion: impl Fn(usize) -> Option<MotionSample>,
    cx: &App,
    mut decorate: impl FnMut(usize, Stateful<Div>) -> Stateful<Div>,
) -> Vec<AnyElement> {
    let mut children = Vec::new();
    let mut last_group: Option<&SharedString> = None;
    for (index, item) in items.iter().enumerate() {
        let motion = row_motion(index);
        if item.group.as_ref() != last_group {
            if let Some(group) = item.group.as_ref() {
                children.push(group_title(group, motion, cx));
            }
            last_group = item.group.as_ref();
        }
        let row = render_row(index, item, index == selected, motion, cx);
        children.push(decorate(index, row).into_any_element());
    }
    children
}

pub(crate) fn empty_body(message: String, cx: &App) -> AnyElement {
    div()
        .px(px(14.))
        .py(px(8.))
        .text_size(px(13.))
        .text_color(cx.theme().colors().text_muted)
        .child(message)
        .into_any_element()
}

/// A settled Moon Bar for the design card: same chrome, column and rows as
/// the live bar, with a static input in place of the editor.
pub(crate) fn render_preview(
    mode: &MoonBarMode,
    typed: Option<&str>,
    items: &[MoonBarItem],
    selected: usize,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let input = match typed {
        Some(text) => h_flex()
            .items_center()
            .text_color(colors.text)
            .child(SharedString::from(text.to_string()))
            .child(
                div()
                    .w(px(2.))
                    .h(px(16.))
                    .bg(cx.theme().players().local().cursor),
            )
            .into_any_element(),
        None => div()
            .text_color(colors.text_placeholder)
            .child(placeholder(mode))
            .into_any_element(),
    };
    let body = if items.is_empty() {
        empty_body(empty_message(mode, typed.unwrap_or(""), false), cx)
    } else {
        v_flex()
            .children(render_row_list(items, selected, |_| None, cx, |_, row| row))
            .into_any_element()
    };
    bar_chrome(matches!(mode, MoonBarMode::Ask), None, cx)
        .child(bar_column(mode, input, true, body, cx))
        .into_any_element()
}

/// The Ask provider's answer for the trailing row: not wanted, no provider, or a task.
enum TrailingAsk {
    None,
    NoProvider,
    Query(Task<Vec<MoonBarItem>>),
}

pub struct MoonBar {
    editor: Entity<editor::Editor>,
    shown: ShownItems,
    pending: Option<u64>,
    query_task: Task<()>,
    selected: usize,
    preview: bool,
    mode: MoonBarMode,
    confirm_when_ready: Option<ConfirmKind>,
    opened_at: Instant,
    /// When the first results landed and the text they were for. Rows only
    /// stagger on that first result set; typing does not animate.
    stagger: Option<(Instant, String)>,
    stagger_used: bool,
    _subscriptions: Vec<gpui::Subscription>,
}

impl MoonBar {
    pub fn new(mode: Option<MoonBarMode>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mode = mode.unwrap_or(MoonBarMode::Files);
        let editor = cx.new(|cx| editor::Editor::single_line(window, cx));
        let placeholder_text = placeholder(&mode);
        editor.update(cx, |editor, cx| {
            editor.set_placeholder_text(&placeholder_text, window, cx);
        });
        let subscription = cx.subscribe_in(&editor, window, |_this, _, event, window, cx| {
            if matches!(event, editor::EditorEvent::BufferEdited) {
                cx.defer_in(window, |this, window, cx| this.schedule_query(window, cx));
            }
        });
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
            opened_at: Instant::now(),
            stagger: None,
            stagger_used: false,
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

    fn raw_text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    fn schedule_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.raw_text(cx);
        let (mode, query) = parse_moon_bar_input(&raw);
        self.mode = mode.clone();
        let placeholder_text = placeholder(&self.mode);
        self.editor.update(cx, |editor, cx| {
            editor.set_placeholder_text(&placeholder_text, window, cx);
        });
        let generation = self.shown.begin_refresh();
        self.pending = Some(generation);
        self.confirm_when_ready = None;

        if matches!(mode, MoonBarMode::Ask)
            && let Some(item) = fallback_ask_item(cx)
        {
            self.finish_query(generation, vec![item], None, window, cx);
            return;
        }

        let Some(provider) = provider_for_mode(&mode, cx) else {
            self.finish_query(generation, Vec::new(), None, window, cx);
            return;
        };
        let trailing_ask = if matches!(mode, MoonBarMode::Files) && !query.trim().is_empty() {
            match provider_for_mode(&MoonBarMode::Ask, cx) {
                Some(ask) => TrailingAsk::Query(ask.query(
                    MoonBarQuery {
                        text: query.clone().into(),
                        selection: None,
                        active_path: None,
                    },
                    window,
                    cx,
                )),
                None => TrailingAsk::NoProvider,
            }
        } else {
            TrailingAsk::None
        };
        let moon_query = MoonBarQuery {
            text: query.into(),
            selection: None,
            active_path: active_path(window, cx),
        };
        let task = provider.query(moon_query, window, cx);
        self.query_task = cx.spawn_in(window, async move |this, cx| {
            let items = task.await;
            let ask_results = match trailing_ask {
                TrailingAsk::None => None,
                TrailingAsk::NoProvider => Some(None),
                TrailingAsk::Query(task) => Some(Some(task.await)),
            };
            this.update_in(cx, |this, window, cx| {
                this.finish_query(generation, items, ask_results, window, cx);
            })
            .log_err();
        });
    }

    fn finish_query(
        &mut self,
        generation: u64,
        mut items: Vec<MoonBarItem>,
        ask_results: Option<Option<Vec<MoonBarItem>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = self.raw_text(cx);
        // V-CMP-06: the Ask row is always last under Files results.
        if let Some(ask_results) = ask_results {
            let query = parse_moon_bar_input(&raw).1;
            if let Some(ask_row) = trailing_ask_item(&query, ask_results.as_deref()) {
                items.retain(|item| {
                    item.id.as_ref() != ASK_TRAILING_ID && item.id.as_ref() != ASK_SETUP_ID
                });
                // Only ROW_LIMIT rows are shown; keep room so the Ask row is never cut.
                items.truncate(ROW_LIMIT - 1);
                items.push(ask_row);
            }
        }
        if !self.shown.apply(generation, items) {
            return;
        }
        self.update_stagger(raw);
        let ready = self.pending == Some(generation);
        self.pending = None;
        self.selected = 0;
        if ready && let Some(kind) = self.confirm_when_ready.take() {
            self.confirm(kind, window, cx);
            return;
        }
        cx.notify();
    }

    fn update_stagger(&mut self, raw: String) {
        if let Some((_, staggered_text)) = &self.stagger
            && *staggered_text != raw
        {
            self.stagger = None;
        }
        if !self.stagger_used && !self.shown.items().is_empty() {
            self.stagger_used = true;
            self.stagger = Some((Instant::now(), raw));
        }
    }

    fn confirm(&mut self, kind: ConfirmKind, window: &mut Window, cx: &mut Context<Self>) {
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
            let query = parse_moon_bar_input(&self.raw_text(cx)).1;
            let Some(provider) = provider_for_mode(&MoonBarMode::Ask, cx) else {
                return;
            };
            // MB-03: the Ask row hands the query to the default agent in Orbit,
            // which is the Ask provider's secondary action.
            let item = MoonBarItem::new("inline-ask", query);
            provider.confirm(&item, ConfirmKind::Secondary, window, cx);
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

    fn take_selected(&mut self) -> Option<MoonBarItem> {
        let selected = self.selected;
        let items = self.shown.items_mut();
        if selected >= items.len() {
            return None;
        }
        Some(items.swap_remove(selected))
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        self.confirm(ConfirmKind::Primary, window, cx);
    }

    fn confirm_secondary(
        &mut self,
        _: &menu::SecondaryConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm(ConfirmKind::Secondary, window, cx);
    }

    fn toggle_preview(&mut self, _: &TogglePreview, _: &mut Window, cx: &mut Context<Self>) {
        self.preview = !self.preview;
        cx.notify();
    }

    fn editor_cancel(
        &mut self,
        _: &editor::actions::Cancel,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(DismissEvent);
    }

    #[cfg(test)]
    pub(crate) fn row_labels(&self) -> Vec<String> {
        self.shown
            .items()
            .iter()
            .map(|item| item.label.to_string())
            .collect()
    }

    fn render_body(&self, reduce_motion: bool, now: Instant, cx: &mut Context<Self>) -> AnyElement {
        let items = self.shown.items();
        let items = items.get(..items.len().min(ROW_LIMIT)).unwrap_or(items);
        if items.is_empty() {
            let query = parse_moon_bar_input(&self.raw_text(cx)).1;
            return empty_body(
                empty_message(&self.mode, &query, self.pending.is_some()),
                cx,
            );
        }
        let stagger_elapsed = self
            .stagger
            .as_ref()
            .map(|(started_at, _)| now.saturating_duration_since(*started_at));
        let children = render_row_list(
            items,
            self.selected,
            |index| stagger_elapsed.and_then(|elapsed| sample_row(index, elapsed, reduce_motion)),
            cx,
            |index, row| {
                row.cursor_pointer().on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        this.selected = index;
                        this.confirm(ConfirmKind::Primary, window, cx);
                    },
                ))
            },
        );
        v_flex()
            .id("moon-bar-rows")
            .flex_shrink(1.)
            .min_h_0()
            .overflow_y_scroll()
            .children(children)
            .into_any_element()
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

impl Focusable for MoonBar {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.editor.read(cx).focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for MoonBar {}

impl ModalView for MoonBar {}

impl Render for MoonBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let reduce_motion = cx.reduce_motion();
        let frame_motion =
            sample_open(now.saturating_duration_since(self.opened_at), reduce_motion);
        let staggering = self.stagger.as_ref().is_some_and(|(started_at, _)| {
            !reduce_motion && now.saturating_duration_since(*started_at) < stagger_duration()
        });
        if !staggering {
            self.stagger = None;
        }
        if frame_motion.is_some() || staggering {
            window.request_animation_frame();
        }

        let show_preview = self.preview && window.viewport_size().width >= px(1280.);
        let ask_mode = matches!(self.mode, MoonBarMode::Ask);
        let ask_available = ask_mode_available(cx);
        let body = self.render_body(reduce_motion, now, cx);
        let input = self.editor.clone().into_any_element();
        let column = bar_column(&self.mode, input, ask_available, body, cx);
        let border_width = cx.theme().moon_tokens().border_width;
        let border_variant = cx.theme().colors().border_variant;

        bar_chrome(ask_mode, frame_motion, cx)
            .key_context("MoonBar")
            .when(show_preview, |this| this.w(px(1040.)))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::editor_cancel))
            .on_action(cx.listener(Self::confirm_primary))
            .on_action(cx.listener(Self::confirm_secondary))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::toggle_preview))
            .child(column)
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

    #[test]
    fn open_motion_settles_after_160ms_and_reduce_motion_crossfades() {
        let start = sample_open(Duration::ZERO, false).expect("start");
        assert_eq!(start.opacity, 0.);
        assert_eq!(start.offset_y, -4.);
        let middle = sample_open(Duration::from_millis(80), false).expect("middle");
        assert!(middle.opacity > 0. && middle.opacity < 1.);
        assert!(middle.offset_y < 0. && middle.offset_y > -4.);
        assert!(sample_open(Duration::from_millis(160), false).is_none());

        let reduced = sample_open(Duration::from_millis(60), true).expect("crossfade");
        assert_eq!(reduced.offset_y, 0.);
        assert!((reduced.opacity - 0.5).abs() < 0.01);
        assert!(sample_open(Duration::from_millis(120), true).is_none());
    }

    #[test]
    fn rows_stagger_24ms_for_six_rows_and_not_under_reduce_motion() {
        let at = Duration::from_millis(24);
        assert!(sample_row(0, at, false).is_some_and(|sample| sample.opacity > 0.));
        assert_eq!(
            sample_row(1, at, false).map(|sample| sample.opacity),
            Some(0.)
        );
        let late = Duration::from_millis(24 * 5 + 1);
        assert!(sample_row(5, late, false).is_some_and(|sample| sample.opacity > 0.));
        assert_eq!(sample_row(9, late, false), sample_row(5, late, false));
        assert!(sample_row(5, Duration::from_millis(24 * 5 + 160), false).is_none());
        assert!(sample_row(3, Duration::ZERO, true).is_none());
        assert_eq!(stagger_duration(), Duration::from_millis(280));
    }

    #[test]
    fn chip_placeholder_and_highlight_ranges() {
        assert_eq!(mode_chip(&MoonBarMode::Files).as_ref(), "files");
        assert_eq!(mode_chip(&MoonBarMode::Commands).as_ref(), "cmd");
        assert_eq!(mode_chip(&MoonBarMode::Ask).as_ref(), "agent");
        assert_eq!(
            placeholder(&MoonBarMode::Files),
            "Search files, commands, symbols…"
        );
        assert_eq!(placeholder(&MoonBarMode::Ask), "Ask an agent");
        assert_eq!(merged_ranges(&[2..3, 0..1, 1..2, 5..6]), vec![0..3, 5..6]);
        assert_eq!(
            empty_message(&MoonBarMode::Files, "zz", false),
            "No files match \"zz\""
        );
        assert_eq!(empty_message(&MoonBarMode::Files, "zz", true), "");
    }

    struct ReadyAsk;

    impl MoonBarProvider for ReadyAsk {
        fn mode(&self) -> MoonBarMode {
            MoonBarMode::Ask
        }

        fn placeholder(&self) -> gpui::SharedString {
            "Ask an agent".into()
        }

        fn query(
            &self,
            query: MoonBarQuery,
            _window: &mut Window,
            _cx: &mut App,
        ) -> Task<Vec<MoonBarItem>> {
            Task::ready(vec![
                MoonBarItem::new("inline-ask", query.text)
                    .with_icon(ui::IconName::AgentClaude)
                    .with_detail("↵ Edit here · ⌘↵ Send to Claude"),
            ])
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
    async fn typed_files_query_ends_with_the_named_ask_row(cx: &mut TestAppContext) {
        let app_state = init_workspace(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/root"), json!({ "src": { "retry.rs": "" } }))
            .await;
        let mut scope = cx.update(|cx| {
            let mut scope = moon_kernel::EffectScope::default();
            workspace_spi::register_moon_bar_provider(&mut scope, cx, Rc::new(ReadyAsk));
            scope
        });
        let project =
            project::Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
        let (multi, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
        open_mode(&workspace, MoonBarMode::Files, cx);
        let bar = workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<MoonBar>(cx).expect("moon bar")
        });
        bar.update_in(cx, |bar, window, cx| {
            bar.editor
                .update(cx, |editor, cx| editor.set_text("retr", window, cx));
        });
        cx.run_until_parked();
        let labels = bar_labels(&workspace, cx);
        assert_eq!(
            labels.first().map(String::as_str),
            Some("retry.rs"),
            "{labels:?}"
        );
        assert_eq!(
            labels.last().map(String::as_str),
            Some("Ask Claude: “retr…”"),
            "{labels:?}"
        );
        cx.cx.update(|app_cx| scope.dispose(app_cx));
    }

    #[gpui::test]
    async fn opening_files_lists_project_files_before_typing(cx: &mut TestAppContext) {
        let app_state = init_workspace(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/root"), json!({ "notes.md": "hello" }))
            .await;
        let project =
            project::Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
        let (multi, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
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
        let (multi, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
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
        assert_eq!(
            queries.get(),
            2,
            "set_mode(Files) on empty text did not query"
        );
        assert_eq!(bar_labels(&workspace, cx), vec!["second".to_string()]);
        cx.cx.update(|app_cx| scope.dispose(app_cx));
    }

    #[gpui::test]
    async fn enter_on_a_note_row_leaves_the_bar_open(cx: &mut TestAppContext) {
        let app_state = init_workspace(cx);
        let project = project::Project::test(app_state.fs.clone(), [], cx).await;
        let (multi, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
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
