use gpui::{AnyElement, ClickEvent, FontWeight, Hsla, Pixels};

use crate::{PhaseLoader, PhaseLoaderVariant, prelude::*};

/// Sidebar panel header height (spec 11 §2.2).
pub const SIDEBAR_HEADER_HEIGHT: Pixels = px(36.0);
/// Sidebar footer height (spec 11 §2.2).
pub const SIDEBAR_FOOTER_HEIGHT: Pixels = px(26.0);
/// Tree and list rows in the sidebar.
pub const SIDEBAR_ROW_HEIGHT: Pixels = px(24.0);
/// Skeleton rows never exceed this many (spec 11 §2.6, "Đang quét").
pub const SKELETON_MAX_ROWS: usize = 6;

/// The 36px header of a sidebar panel: an overline title such as "SEARCH" or a custom left slot,
/// then trailing actions.
#[derive(IntoElement)]
pub struct SidebarPanelHeader {
    title: Option<SharedString>,
    start: Vec<AnyElement>,
    end: Vec<AnyElement>,
}

impl SidebarPanelHeader {
    pub fn new() -> Self {
        Self {
            title: None,
            start: Vec::new(),
            end: Vec::new(),
        }
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn start_slot(mut self, element: impl IntoElement) -> Self {
        self.start.push(element.into_any_element());
        self
    }

    pub fn end_slot(mut self, element: impl IntoElement) -> Self {
        self.end.push(element.into_any_element());
        self
    }
}

impl RenderOnce for SidebarPanelHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .h(SIDEBAR_HEADER_HEIGHT)
            .flex_none()
            .pl(px(12.0))
            .pr(px(6.0))
            .gap(px(8.0))
            .justify_between()
            .child(
                h_flex()
                    .min_w_0()
                    .gap(px(8.0))
                    .when_some(self.title, |this, title| {
                        this.child(overline_label(title, cx.theme().colors().text_muted))
                    })
                    .children(self.start),
            )
            .child(h_flex().flex_none().gap(px(2.0)).children(self.end))
    }
}

/// Uppercase 11/600 label used for panel titles and group names ("RECENT", "LOCAL").
pub fn overline_label(text: impl Into<SharedString>, color: Hsla) -> impl IntoElement {
    let text: SharedString = text.into();
    div()
        .text_size(px(11.0))
        .line_height(px(16.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(SharedString::from(text.to_uppercase()))
}

/// The 26px footer of a sidebar panel: an optional phase loader, a left text and a right text.
#[derive(IntoElement)]
pub struct SidebarFooter {
    start: SharedString,
    end: Option<AnyElement>,
    loader: Option<PhaseLoader>,
}

impl SidebarFooter {
    pub fn new(start: impl Into<SharedString>) -> Self {
        Self {
            start: start.into(),
            end: None,
            loader: None,
        }
    }

    pub fn end(mut self, element: impl IntoElement) -> Self {
        self.end = Some(element.into_any_element());
        self
    }

    /// Shows a 10px phase loader before the text. `phase` pins the frame for previews.
    pub fn loading(mut self, id: impl Into<ElementId>, phase: Option<f32>) -> Self {
        let loader = PhaseLoader::new(id)
            .size(px(10.0))
            .variant(PhaseLoaderVariant::Human);
        self.loader = Some(match phase {
            Some(phase) => loader.phase_override(phase),
            None => loader,
        });
        self
    }
}

impl RenderOnce for SidebarFooter {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        h_flex()
            .h(SIDEBAR_FOOTER_HEIGHT)
            .flex_none()
            .px(px(10.0))
            .gap(px(6.0))
            .border_t_1()
            .border_color(colors.border_variant)
            .text_size(px(11.0))
            .text_color(colors.text_muted)
            .children(self.loader)
            .child(div().flex_1().min_w_0().truncate().child(self.start))
            .children(self.end)
    }
}

/// Up to six placeholder bars, shown only after 400ms of loading.
#[derive(IntoElement)]
pub struct SkeletonRows {
    rows: usize,
    indented: bool,
}

/// Widths and indents repeat so the placeholder reads as a tree, not a table.
const SKELETON_PATTERN: [(f32, f32); SKELETON_MAX_ROWS] = [
    (0.0, 0.42),
    (12.0, 0.56),
    (24.0, 0.48),
    (12.0, 0.64),
    (24.0, 0.52),
    (0.0, 0.38),
];

impl SkeletonRows {
    pub fn new(rows: usize) -> Self {
        Self {
            rows: rows.min(SKELETON_MAX_ROWS),
            indented: true,
        }
    }

    /// Bars start at the same edge (lists rather than trees).
    pub fn flat(mut self) -> Self {
        self.indented = false;
        self
    }
}

impl RenderOnce for SkeletonRows {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let color = cx.theme().colors().ghost_element_hover;
        v_flex()
            .w_full()
            .py(px(4.0))
            .children(
                SKELETON_PATTERN
                    .iter()
                    .take(self.rows)
                    .map(|(indent, width)| {
                        let indent = if self.indented { *indent } else { 0.0 };
                        h_flex()
                            .h(SIDEBAR_ROW_HEIGHT)
                            .w_full()
                            .pl(px(20.0 + indent))
                            .pr(px(20.0))
                            .child(
                                div()
                                    .h(px(8.0))
                                    .w(relative(*width))
                                    .rounded(px(4.0))
                                    .bg(color),
                            )
                    }),
            )
    }
}

/// A pill that filters a list: scope chips (All · Changed 7) and search filter chips
/// (Use .gitignore). Selected = Selene subtle fill and border.
#[derive(IntoElement)]
pub struct ToggleChip {
    id: ElementId,
    label: SharedString,
    count: Option<usize>,
    selected: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl ToggleChip {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            count: None,
            selected: false,
            on_click: None,
        }
    }

    pub fn count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    pub fn text(&self) -> String {
        match self.count {
            Some(count) => format!("{} {count}", self.label),
            None => self.label.to_string(),
        }
    }
}

impl RenderOnce for ToggleChip {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();
        let text = self.text();
        let (background, border, text_color) = if self.selected {
            (moon.accent_human_subtle, moon.accent_human, colors.text)
        } else {
            (
                gpui::transparent_black(),
                colors.border_variant,
                colors.text_muted,
            )
        };
        h_flex()
            .id(self.id)
            .h(px(20.0))
            .px(px(7.0))
            .rounded_full()
            .border_1()
            .border_color(border)
            .bg(background)
            .text_size(px(12.0))
            .text_color(text_color)
            .cursor_pointer()
            .when(!self.selected, |this| {
                this.hover(|style| style.bg(colors.ghost_element_hover))
            })
            .child(text)
            .when_some(self.on_click, |this, handler| this.on_click(handler))
    }
}

/// How an inline notice reads. Warning always carries ▲ (never colour alone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Warning,
    Error,
}

impl NoticeKind {
    pub fn icon(self) -> IconName {
        match self {
            Self::Info => IconName::Info,
            Self::Warning => IconName::Warning,
            Self::Error => IconName::XCircle,
        }
    }
}

/// An inline callout inside a panel: literal message plus one or two link actions
/// ("Moon can't read private/. Permission denied." · Grant access… · Hide folder).
#[derive(IntoElement)]
pub struct InlineNotice {
    kind: NoticeKind,
    icon: Option<IconName>,
    message: AnyElement,
    actions: Vec<AnyElement>,
}

impl InlineNotice {
    pub fn new(kind: NoticeKind, message: impl IntoElement) -> Self {
        Self {
            kind,
            icon: None,
            message: message.into_any_element(),
            actions: Vec::new(),
        }
    }

    /// Replaces the kind's icon, e.g. a lock for push failures or a cloud for offline roots.
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }
}

impl RenderOnce for InlineNotice {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let status = cx.theme().status();
        let moon = cx.theme().moon();
        let (background, icon_color) = match self.kind {
            NoticeKind::Info => (moon.accent_human_subtle, moon.accent_human_text),
            NoticeKind::Warning => (status.warning_background.opacity(0.35), status.warning),
            NoticeKind::Error => (status.error_background.opacity(0.35), status.error),
        };
        h_flex()
            .w_full()
            .items_start()
            .gap(px(8.0))
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(6.0))
            .bg(background)
            .child(
                div().pt(px(2.0)).child(
                    Icon::new(self.icon.unwrap_or(self.kind.icon()))
                        .size(IconSize::Small)
                        .color(Color::Custom(icon_color)),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.0))
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(cx.theme().colors().text)
                    .child(self.message)
                    .when(!self.actions.is_empty(), |this| {
                        this.child(h_flex().gap(px(12.0)).children(self.actions))
                    }),
            )
    }
}

/// A text link in Selene, used for notice actions and "Show 500 more" rows.
#[derive(IntoElement)]
pub struct LinkText {
    id: ElementId,
    label: SharedString,
    color: Option<Hsla>,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl LinkText {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            color: None,
            on_click: None,
        }
    }

    /// Overrides the Selene colour, e.g. Harvest for "⊚ Ask agent" offers.
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for LinkText {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let color = self.color.unwrap_or(cx.theme().moon().accent_human_text);
        div()
            .id(self.id)
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(color)
            .cursor_pointer()
            .hover(|style| style.underline())
            .child(self.label)
            .when_some(self.on_click, |this, handler| this.on_click(handler))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_never_exceeds_six_rows() {
        assert_eq!(SkeletonRows::new(20).rows, SKELETON_MAX_ROWS);
        assert_eq!(SkeletonRows::new(3).rows, 3);
    }

    #[test]
    fn chip_text_includes_the_count() {
        assert_eq!(ToggleChip::new("c", "Changed").count(7).text(), "Changed 7");
        assert_eq!(ToggleChip::new("a", "All").text(), "All");
    }
}
