//! The Outline panel parts of the Workspace controls card, shared by the live
//! [`crate::OutlinePanel`] and the card previews ([`cell`]).

use std::{rc::Rc, time::Duration};

use gpui::{AnyElement, ClickEvent, FontWeight, Hsla};
use ui::{
    EmptyState, SIDEBAR_ROW_HEIGHT, SidebarFooter, SidebarPanelHeader, SkeletonRows, prelude::*,
};

pub type OutlineClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Previews pin the phase loader so goldens do not depend on the animation clock.
const SCENE_PHASE: f32 = 0.25;

/// Loading shows nothing for the first 400ms, then the skeleton (spec 11 §1).
pub const SKELETON_DELAY: Duration = Duration::from_millis(400);

pub fn shows_skeleton(elapsed: Duration) -> bool {
    elapsed >= SKELETON_DELAY
}

/// The Outline cells of the Workspace controls card: id, width, height.
pub const OUTLINE_PANEL_CELLS: &[(&str, f32, f32)] = &[
    ("outline-symbols", 300.0, 330.0),
    ("outline-loading", 300.0, 330.0),
    ("outline-unsupported", 300.0, 330.0),
];

/// Leading keywords that name a symbol's kind in outline text ("struct Client", "fn send").
const KIND_KEYWORDS: &[&str] = &[
    "struct",
    "enum",
    "union",
    "trait",
    "impl",
    "type",
    "mod",
    "fn",
    "const",
    "static",
    "macro",
    "class",
    "interface",
    "function",
    "def",
    "let",
    "var",
];

/// Splits "pub(crate) async fn send" into the kind keyword ("fn") and the name ("send").
pub fn split_symbol_kind(text: &str) -> (Option<&str>, &str) {
    let mut rest = text.trim_start();
    loop {
        let Some((word, after)) = rest.split_once(' ') else {
            return (None, text.trim());
        };
        if KIND_KEYWORDS.contains(&word) {
            return (Some(word), after.trim_start());
        }
        let is_modifier = word.starts_with("pub")
            || matches!(word, "async" | "unsafe" | "export" | "default" | "extern");
        if !is_modifier {
            return (None, text.trim());
        }
        rest = after.trim_start();
    }
}

/// The syntax colour of a kind keyword: types, functions, then everything else as keywords.
pub fn kind_color(kind: &str, cx: &App) -> Hsla {
    let capture = match kind {
        "struct" | "enum" | "union" | "trait" | "type" | "class" | "interface" => "type",
        "fn" | "function" | "def" | "macro" => "function",
        _ => "keyword",
    };
    cx.theme()
        .syntax()
        .style_for_name(capture)
        .and_then(|style| style.color)
        .unwrap_or(cx.theme().colors().text_muted)
}

/// The 2px Selene bar on the left of the selected symbol.
pub fn selection_bar(cx: &App) -> impl IntoElement {
    div()
        .absolute()
        .left_0()
        .top(px(3.0))
        .bottom(px(3.0))
        .w(px(2.0))
        .rounded(px(2.0))
        .bg(cx.theme().moon().accent_human)
}

/// The 36px Outline header: "OUTLINE", the file name dimmed, then filter, collapse and ⋯.
#[derive(IntoElement)]
pub struct OutlinePanelHeader {
    file_name: Option<SharedString>,
    show_tools: bool,
    on_filter: Option<OutlineClickHandler>,
    on_collapse: Option<OutlineClickHandler>,
    menu: Option<AnyElement>,
}

impl OutlinePanelHeader {
    pub fn new(file_name: Option<SharedString>) -> Self {
        Self {
            file_name,
            show_tools: true,
            on_filter: None,
            on_collapse: None,
            menu: None,
        }
    }

    /// Filter and collapse only make sense when the file has an outline.
    pub fn show_tools(mut self, show_tools: bool) -> Self {
        self.show_tools = show_tools;
        self
    }

    pub fn on_filter(mut self, handler: OutlineClickHandler) -> Self {
        self.on_filter = Some(handler);
        self
    }

    pub fn on_collapse(mut self, handler: OutlineClickHandler) -> Self {
        self.on_collapse = Some(handler);
        self
    }

    pub fn menu(mut self, menu: impl IntoElement) -> Self {
        self.menu = Some(menu.into_any_element());
        self
    }
}

impl RenderOnce for OutlinePanelHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut header = SidebarPanelHeader::new().title(ui_text::text!("Outline"));
        if let Some(file_name) = self.file_name {
            header = header.start_slot(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(cx.theme().colors().text_placeholder)
                    .child(file_name),
            );
        }
        if self.show_tools {
            let on_filter = self.on_filter;
            let on_collapse = self.on_collapse;
            header = header
                .end_slot(
                    IconButton::new("outline-filter", IconName::Filter)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .when_some(on_filter, |this, handler| {
                            this.on_click(move |event, window, cx| handler(event, window, cx))
                        }),
                )
                .end_slot(
                    IconButton::new("outline-collapse", IconName::ChevronUpDown)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .when_some(on_collapse, |this, handler| {
                            this.on_click(move |event, window, cx| handler(event, window, cx))
                        }),
                );
        }
        let menu = self.menu.unwrap_or_else(|| {
            IconButton::new("outline-more", IconName::Ellipsis)
                .icon_size(IconSize::Small)
                .icon_color(Color::Muted)
                .into_any_element()
        });
        header.end_slot(menu)
    }
}

/// One symbol row of the card: chevron slot, kind keyword in mono, then the name.
#[derive(IntoElement)]
pub struct OutlineSymbolRow {
    id: ElementId,
    text: SharedString,
    depth: usize,
    expanded: Option<bool>,
    selected: bool,
    hovered: bool,
}

impl OutlineSymbolRow {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>, depth: usize) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            depth,
            expanded: None,
            selected: false,
            hovered: false,
        }
    }

    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn hovered(mut self, hovered: bool) -> Self {
        self.hovered = hovered;
        self
    }
}

impl RenderOnce for OutlineSymbolRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let (kind, name) = split_symbol_kind(&self.text);
        let name = SharedString::from(name.to_string());
        let chevron = match self.expanded {
            Some(expanded) => Icon::new(if expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(IconSize::Custom(rems_from_px(px(12.0))))
            .color(Color::Custom(colors.text_placeholder))
            .into_any_element(),
            None => div().size(px(12.0)).into_any_element(),
        };
        h_flex()
            .id(self.id)
            .relative()
            .h(SIDEBAR_ROW_HEIGHT)
            .w_full()
            .pl(px(8.0 + self.depth as f32 * 12.0))
            .pr(px(8.0))
            .gap(px(5.0))
            .when(self.selected, |this| {
                this.bg(colors.ghost_element_selected)
                    .child(selection_bar(cx))
            })
            .when(self.hovered && !self.selected, |this| {
                this.bg(colors.ghost_element_hover)
            })
            .child(chevron)
            .child(
                h_flex()
                    .min_w_0()
                    .gap(px(4.0))
                    .when_some(kind, |this, kind| {
                        this.child(
                            div()
                                .font_buffer(cx)
                                .text_size(px(10.0))
                                .line_height(px(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(kind_color(kind, cx))
                                .child(SharedString::from(kind.to_string())),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .text_color(colors.text)
                            .child(name),
                    ),
            )
    }
}

pub fn waiting_for_server_label(server: Option<&str>) -> SharedString {
    match server {
        Some(server) => ui_text::text!("Waiting for {server}…", server = server),
        None => ui_text::text!("Reading symbols…"),
    }
}

/// Skeleton rows while symbols load (only after 400ms, like every loading state).
pub fn outline_loading_body() -> impl IntoElement {
    div().px(px(4.0)).py(px(6.0)).child(SkeletonRows::new(6))
}

pub fn outline_loading_footer(server: Option<&str>, phase: Option<f32>) -> SidebarFooter {
    SidebarFooter::new(waiting_for_server_label(server)).loading("outline-loading-footer", phase)
}

/// Empty state #16: the file's language has no outline.
pub fn outline_unsupported_state(
    language: &str,
    on_find_extension: Option<OutlineClickHandler>,
) -> EmptyState {
    EmptyState::new(ui_text::text!(
        "No outline for {language}",
        language = language
    ))
    .compact()
    .subtitle(ui_text::text!(
        "Outline needs a language server for this file type."
    ))
    .action(
        Button::new("outline-find-extension", ui_text::text!("Find extension"))
            .style(ButtonStyle::Secondary)
            .size(ButtonSize::Small)
            .label_size(LabelSize::Small)
            .when_some(on_find_extension, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            }),
    )
}

fn panel_frame(cx: &App) -> Div {
    v_flex()
        .size_full()
        .overflow_hidden()
        .bg(cx.theme().moon().surface_panel)
        .border_1()
        .border_color(cx.theme().colors().border_variant)
        .rounded(px(8.0))
}

/// A preview cell of the Workspace controls card, drawn with the same parts as the live panel.
pub fn cell(id: &str, _window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let file_name = Some(SharedString::new_static("client.rs"));
    let element = match id {
        "outline-symbols" => panel_frame(cx)
            .child(OutlinePanelHeader::new(file_name))
            .child(OutlineSymbolRow::new("symbol-client", "struct Client", 0).expanded(true))
            .child(OutlineSymbolRow::new("symbol-new", "fn new", 1))
            .child(OutlineSymbolRow::new("symbol-send", "fn send", 1).selected(true))
            .child(OutlineSymbolRow::new("symbol-backoff", "fn backoff", 1).hovered(true))
            .child(
                OutlineSymbolRow::new("symbol-retry-error", "enum RetryError", 0).expanded(false),
            )
            .child(OutlineSymbolRow::new("symbol-tests", "mod tests", 0).expanded(false))
            .into_any_element(),
        "outline-loading" => panel_frame(cx)
            .child(OutlinePanelHeader::new(file_name))
            .child(outline_loading_body())
            .child(div().flex_1())
            .child(outline_loading_footer(
                Some("rust-analyzer"),
                Some(SCENE_PHASE),
            ))
            .into_any_element(),
        "outline-unsupported" => panel_frame(cx)
            .child(OutlinePanelHeader::new(None).show_tools(false))
            .child(outline_unsupported_state("Plain Text", None))
            .into_any_element(),
        _ => return None,
    };
    Some(element)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_keyword_is_split_from_the_name() {
        assert_eq!(
            split_symbol_kind("struct Client"),
            (Some("struct"), "Client")
        );
        assert_eq!(
            split_symbol_kind("pub(crate) async fn send"),
            (Some("fn"), "send")
        );
        assert_eq!(split_symbol_kind("mod tests"), (Some("mod"), "tests"));
        assert_eq!(split_symbol_kind("Client"), (None, "Client"));
        assert_eq!(
            split_symbol_kind("## Heading two"),
            (None, "## Heading two")
        );
    }

    #[test]
    fn skeleton_waits_400ms() {
        assert!(!shows_skeleton(Duration::from_millis(399)));
        assert!(shows_skeleton(Duration::from_millis(400)));
    }

    #[test]
    fn waiting_label_names_the_server() {
        assert_eq!(
            waiting_for_server_label(Some("rust-analyzer")).as_ref(),
            "Waiting for rust-analyzer…"
        );
        assert_eq!(waiting_for_server_label(None).as_ref(), "Reading symbols…");
    }
}
