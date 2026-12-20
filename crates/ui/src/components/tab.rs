use gpui::{AnyElement, BoxShadow, FontWeight, IntoElement, Role, Stateful, point};
use smallvec::SmallVec;

use crate::prelude::*;
use crate::{
    IconButtonShape, PhaseLoader, PhaseLoaderVariant, SlideTrack, StatusGlyph, StatusGlyphKind,
    TabBar, TerminatorVariant,
};

/// Matches `workspace::moon_frame::TAB_BAR_HEIGHT` (design 07 §6 / EditorTab).
const TAB_HEIGHT: Pixels = px(34.);
const TAB_PADDING_X: Pixels = px(14.);
const TAB_GAP: Pixels = px(8.);
/// The close button and the state indicator share one 20×20 slot.
pub const TAB_SLOT_SIZE: Pixels = px(20.);
const AGENT_PHASE_SIZE: Pixels = px(8.);
const FILE_CONFLICT_TRIANGLE_SIZE: Pixels = px(8.);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TabCloseSide {
    Start,
    End,
}

/// The state mark in a tab's indicator slot. Each state has its own shape, not just its own
/// color (EditorTab card): only one is shown, the most urgent first.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TabIndicator {
    /// An agent is writing to the file right now: Harvest phase glyph 8px.
    AgentEditing,
    /// The agent's edits conflict with local changes: ◐ Harvest + ▲.
    AgentConflicted,
    /// An agent edited the file and the edits are not reviewed yet: ◐ Harvest 8px.
    AgentPendingReview,
    /// The file changed on disk while it has unsaved changes: ▲ warning 8px.
    FileConflict,
    /// Unsaved changes: solid 6px dot, `text.primary` @70%.
    Modified,
}

/// What is known about a tab's file, from which [`TabIndicator::resolve`] picks the mark.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TabFileState {
    pub agent_editing: bool,
    pub agent_conflicted: bool,
    pub agent_pending_review: bool,
    pub file_conflict: bool,
    pub modified: bool,
}

impl TabIndicator {
    pub fn resolve(state: TabFileState) -> Option<Self> {
        if state.agent_editing {
            Some(Self::AgentEditing)
        } else if state.agent_conflicted {
            Some(Self::AgentConflicted)
        } else if state.agent_pending_review {
            Some(Self::AgentPendingReview)
        } else if state.file_conflict {
            Some(Self::FileConflict)
        } else if state.modified {
            Some(Self::Modified)
        } else {
            None
        }
    }

    /// The underline of the active tab turns Harvest while an agent edits its file.
    pub fn terminator_variant(indicator: Option<Self>, pane_focused: bool) -> TerminatorVariant {
        if !pane_focused {
            TerminatorVariant::Unfocused
        } else if indicator == Some(Self::AgentEditing) {
            TerminatorVariant::Agent
        } else {
            TerminatorVariant::Human
        }
    }

    fn render(self, id: ElementId) -> AnyElement {
        match self {
            Self::AgentEditing => PhaseLoader::new(id)
                .size(AGENT_PHASE_SIZE)
                .variant(PhaseLoaderVariant::Agent)
                .into_any_element(),
            Self::AgentConflicted => {
                StatusGlyph::new(StatusGlyphKind::AgentConflicted).into_any_element()
            }
            Self::AgentPendingReview => {
                StatusGlyph::new(StatusGlyphKind::AgentUnreviewed).into_any_element()
            }
            Self::FileConflict => StatusGlyph::new(StatusGlyphKind::WarningTriangle)
                .size(FILE_CONFLICT_TRIANGLE_SIZE)
                .into_any_element(),
            Self::Modified => StatusGlyph::new(StatusGlyphKind::Unsaved).into_any_element(),
        }
    }
}

/// The screen reader label of a tab, which reads its state along with its name
/// ("client.rs, edited by Claude, not reviewed").
#[derive(Debug, Default, Clone, Copy)]
pub struct TabAccessibility<'a> {
    pub name: &'a str,
    /// Parent directory shown when another tab has the same name.
    pub detail: Option<&'a str>,
    pub indicator: Option<TabIndicator>,
    /// The agent behind an agent indicator, when known.
    pub agent_name: Option<&'a str>,
    pub preview: bool,
    pub has_errors: bool,
}

impl TabAccessibility<'_> {
    pub fn label(&self) -> String {
        let agent = self.agent_name.unwrap_or("an agent");
        let mut parts = vec![self.name.to_string()];
        if let Some(detail) = self.detail.filter(|detail| !detail.is_empty()) {
            parts.push(detail.to_string());
        }
        if self.preview {
            parts.push("preview".to_string());
        }
        match self.indicator {
            Some(TabIndicator::AgentEditing) => parts.push(format!("being edited by {agent}")),
            Some(TabIndicator::AgentConflicted) => {
                parts.push(format!("edited by {agent}, conflicts with your changes"))
            }
            Some(TabIndicator::AgentPendingReview) => {
                parts.push(format!("edited by {agent}, not reviewed"))
            }
            Some(TabIndicator::FileConflict) => parts.push("modified, changed on disk".to_string()),
            Some(TabIndicator::Modified) => parts.push("modified".to_string()),
            None => {}
        }
        if self.has_errors {
            parts.push("has errors".to_string());
        }
        parts.join(", ")
    }
}

/// The name of a tab, with the parent directory as muted detail when names collide.
/// Preview tabs are italic and nothing else (07 §17.9); files with error diagnostics get a
/// `status.error` label.
pub fn tab_label(
    name: impl Into<SharedString>,
    detail: Option<SharedString>,
    preview: bool,
    has_errors: bool,
    selected: bool,
) -> impl IntoElement {
    let color = if has_errors {
        Color::Error
    } else if selected {
        Color::Default
    } else {
        Color::Muted
    };
    h_flex()
        .gap_1()
        .min_w_0()
        .child(
            Label::new(name)
                .single_line()
                .color(color)
                .when(preview, |label| label.italic()),
        )
        .when_some(detail, |this, detail| {
            this.child(
                Label::new(detail)
                    .single_line()
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        })
}

/// The 20×20 close button of a tab, before its click handler and tooltip.
pub fn tab_close_button(id: impl Into<ElementId>) -> IconButton {
    IconButton::new(id, IconName::Close)
        .shape(IconButtonShape::Square)
        .icon_color(Color::Muted)
        .size(ButtonSize::None)
        .width(TAB_SLOT_SIZE)
        .height(TAB_SLOT_SIZE.into())
        .icon_size(IconSize::Small)
}

#[derive(IntoElement, RegisterComponent)]
pub struct Tab {
    id: ElementId,
    div: Stateful<Div>,
    selected: bool,
    force_hover: bool,
    indicator: Option<TabIndicator>,
    underline_anchor: Option<SlideTrack>,
    close_side: TabCloseSide,
    start_slot: Option<AnyElement>,
    end_slot: Option<AnyElement>,
    children: SmallVec<[AnyElement; 2]>,
}

impl Tab {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            div: div()
                .id(id.clone())
                .debug_selector(|| format!("TAB-{}", id)),
            id,
            selected: false,
            force_hover: false,
            indicator: None,
            underline_anchor: None,
            close_side: TabCloseSide::End,
            start_slot: None,
            end_slot: None,
            children: SmallVec::new(),
        }
    }

    pub fn close_side(mut self, close_side: TabCloseSide) -> Self {
        self.close_side = close_side;
        self
    }

    /// The state mark shown in the slot shared with the close button. Hovering the tab
    /// swaps it for the close button.
    pub fn indicator(mut self, indicator: Option<TabIndicator>) -> Self {
        self.indicator = indicator;
        self
    }

    /// Draws the hover state without a pointer, for previews and visual tests.
    pub fn force_hover(mut self, force_hover: bool) -> Self {
        self.force_hover = force_hover;
        self
    }

    /// Marks this tab as the one the tab bar's [`crate::TerminatorUnderline`] sits under.
    pub fn underline_anchor(mut self, track: Option<SlideTrack>) -> Self {
        self.underline_anchor = track;
        self
    }

    pub fn start_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.start_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.end_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn content_height(_cx: &App) -> Pixels {
        TAB_HEIGHT - px(1.)
    }

    pub fn container_height(_cx: &App) -> Pixels {
        TAB_HEIGHT
    }
}

impl InteractiveElement for Tab {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.div.interactivity()
    }
}

impl StatefulInteractiveElement for Tab {}

impl Toggleable for Tab {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl ParentElement for Tab {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for Tab {
    #[allow(refining_impl_trait)]
    fn render(self, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let colors = cx.theme().colors();
        let text_color = if self.selected || self.force_hover {
            colors.text
        } else {
            colors.text_muted
        };

        let indicator = self
            .indicator
            .map(|indicator| indicator.render(ElementId::from((self.id.clone(), "indicator"))))
            .or(self.start_slot);
        let has_end_slot = self.end_slot.is_some();
        let force_hover = self.force_hover;
        let slot_layer = || h_flex().absolute().inset_0().justify_center();
        let slot = h_flex()
            .relative()
            .flex_none()
            .size(TAB_SLOT_SIZE)
            .when_some(indicator, |slot, indicator| {
                slot.child(
                    slot_layer()
                        .when(has_end_slot, |layer| {
                            layer
                                .when(force_hover, |layer| layer.invisible())
                                .group_hover("", |style| style.invisible())
                        })
                        .child(indicator),
                )
            })
            .when_some(self.end_slot, |slot, end_slot| {
                slot.child(slot_layer().child(end_slot))
            });

        let content = h_flex()
            .flex_1()
            .min_w_0()
            .gap(TAB_GAP)
            .children(self.children);

        let focus_ring_color = colors.border_focused;
        let focus_shadows = vec![BoxShadow {
            color: focus_ring_color,
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.),
            inset: true,
        }];
        let hover_background = colors.ghost_element_hover;

        self.div
            .group("")
            .role(Role::Tab)
            .aria_selected(self.selected)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .h(TAB_HEIGHT)
            .px(TAB_PADDING_X)
            .gap(TAB_GAP)
            .text_color(text_color)
            .when(self.selected, |this| this.font_weight(FontWeight::MEDIUM))
            .cursor_pointer()
            .focus_visible(move |style| style.shadow(focus_shadows))
            .map(|this| {
                if self.selected {
                    this.bg(colors.tab_active_background)
                } else if force_hover {
                    this.bg(hover_background)
                } else {
                    this.bg(colors.tab_inactive_background)
                        .hover(|style| style.bg(hover_background).text_color(colors.text))
                }
            })
            .map(|this| match self.close_side {
                TabCloseSide::End => this.child(content).child(slot),
                TabCloseSide::Start => this.child(slot).child(content),
            })
            .when_some(self.underline_anchor, |this, track| {
                this.child(track.anchor(self.id.clone()))
            })
    }
}

/// The cells of the "Editor tab" row of the Chrome card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorTabPreviewState {
    Inactive,
    Hover,
    ActiveFocused,
    ActiveUnfocused,
    Preview,
    Modified,
    AgentEditing,
    AgentPendingReview,
    Error,
    SameName,
}

impl EditorTabPreviewState {
    pub const ALL: [Self; 10] = [
        Self::Inactive,
        Self::Hover,
        Self::ActiveFocused,
        Self::ActiveUnfocused,
        Self::Preview,
        Self::Modified,
        Self::AgentEditing,
        Self::AgentPendingReview,
        Self::Error,
        Self::SameName,
    ];

    /// The card cell's caption.
    pub fn caption(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::Hover => "hover",
            Self::ActiveFocused => "active, pane focused",
            Self::ActiveUnfocused => "active, pane unfocused",
            Self::Preview => "preview",
            Self::Modified => "modified",
            Self::AgentEditing => "agent editing",
            Self::AgentPendingReview => "agent pending review",
            Self::Error => "error diagnostics",
            Self::SameName => "same name (detail)",
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Self::Inactive | Self::Hover => "lib.rs",
            Self::ActiveFocused | Self::ActiveUnfocused | Self::AgentEditing => "client.rs",
            Self::Preview => "README.md",
            Self::Modified => "retry.rs",
            Self::AgentPendingReview => "policy.rs",
            Self::Error => "main.rs",
            Self::SameName => "mod.rs",
        }
    }

    fn selected(self) -> bool {
        matches!(
            self,
            Self::ActiveFocused | Self::ActiveUnfocused | Self::AgentEditing
        )
    }

    fn indicator(self) -> Option<TabIndicator> {
        match self {
            Self::Modified => Some(TabIndicator::Modified),
            Self::AgentEditing => Some(TabIndicator::AgentEditing),
            Self::AgentPendingReview => Some(TabIndicator::AgentPendingReview),
            _ => None,
        }
    }

    pub fn accessibility_label(self) -> String {
        TabAccessibility {
            name: self.file_name(),
            detail: (self == Self::SameName).then_some("http"),
            indicator: self.indicator(),
            agent_name: Some("Claude"),
            preview: self == Self::Preview,
            has_errors: self == Self::Error,
        }
        .label()
    }
}

/// Chrome card, "Editor tab" row: one cell drawn from plain data with the same [`Tab`],
/// [`TabBar`] and terminator underline as the live pane.
pub fn editor_tab_preview(
    state: EditorTabPreviewState,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let id = ElementId::from(("editor-tab-preview", state as usize));
    let selected = state.selected();
    let indicator = state.indicator();
    let track = selected.then(|| SlideTrack::keyed(id.clone(), window, cx));
    let file_icon = if state == EditorTabPreviewState::Preview {
        IconName::FileDoc
    } else {
        IconName::FileCode
    };
    let close_button = match state {
        EditorTabPreviewState::Hover => Some(tab_close_button("close tab")),
        _ if selected && indicator.is_none() => Some(tab_close_button("close tab")),
        _ => Some(tab_close_button("close tab").visible_on_hover("")),
    };

    let tab = Tab::new(id.clone())
        .toggle_state(selected)
        .force_hover(state == EditorTabPreviewState::Hover)
        .indicator(indicator)
        .underline_anchor(track.clone())
        .aria_label(state.accessibility_label())
        .end_slot::<IconButton>(close_button)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(TAB_GAP)
                .child(
                    Icon::new(file_icon)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(tab_label(
                    state.file_name(),
                    (state == EditorTabPreviewState::SameName).then(|| "http".into()),
                    state == EditorTabPreviewState::Preview,
                    state == EditorTabPreviewState::Error,
                    selected,
                )),
        );

    let pane_focused = state != EditorTabPreviewState::ActiveUnfocused;
    TabBar::new(id)
        .child(tab)
        .when_some(track, |tab_bar, track| {
            tab_bar.terminator(
                track,
                TabIndicator::terminator_variant(indicator, pane_focused),
            )
        })
}

impl Component for Tab {
    fn scope() -> ComponentScope {
        ComponentScope::Navigation
    }

    fn description() -> &'static str {
        "An editor tab. The tab bar draws the terminator underline under the active tab."
    }

    fn preview(window: &mut Window, cx: &mut App) -> AnyElement {
        let examples = EditorTabPreviewState::ALL
            .into_iter()
            .map(|state| {
                single_example(
                    state.caption(),
                    div()
                        .w(px(260.))
                        .child(editor_tab_preview(state, window, cx))
                        .into_any_element(),
                )
            })
            .collect();
        v_flex()
            .gap_6()
            .child(example_group_with_title("States", examples))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_heights_match_design_34px() {
        assert_eq!(TAB_HEIGHT, px(34.));
        assert_eq!(TAB_SLOT_SIZE, px(20.));
    }

    #[test]
    fn indicator_shows_the_most_urgent_state() {
        assert_eq!(TabIndicator::resolve(TabFileState::default()), None);
        assert_eq!(
            TabIndicator::resolve(TabFileState {
                modified: true,
                ..Default::default()
            }),
            Some(TabIndicator::Modified)
        );
        assert_eq!(
            TabIndicator::resolve(TabFileState {
                modified: true,
                agent_pending_review: true,
                ..Default::default()
            }),
            Some(TabIndicator::AgentPendingReview)
        );
        assert_eq!(
            TabIndicator::resolve(TabFileState {
                agent_pending_review: true,
                agent_editing: true,
                ..Default::default()
            }),
            Some(TabIndicator::AgentEditing)
        );
        assert_eq!(
            TabIndicator::resolve(TabFileState {
                modified: true,
                file_conflict: true,
                ..Default::default()
            }),
            Some(TabIndicator::FileConflict)
        );
    }

    #[test]
    fn terminator_variant_follows_focus_then_agent() {
        assert_eq!(
            TabIndicator::terminator_variant(None, true),
            TerminatorVariant::Human
        );
        assert_eq!(
            TabIndicator::terminator_variant(Some(TabIndicator::AgentEditing), true),
            TerminatorVariant::Agent
        );
        assert_eq!(
            TabIndicator::terminator_variant(Some(TabIndicator::AgentEditing), false),
            TerminatorVariant::Unfocused
        );
        assert_eq!(
            TabIndicator::terminator_variant(Some(TabIndicator::Modified), true),
            TerminatorVariant::Human
        );
    }

    #[test]
    fn accessibility_label_reads_the_state() {
        assert_eq!(
            TabAccessibility {
                name: "client.rs",
                indicator: Some(TabIndicator::AgentPendingReview),
                agent_name: Some("Claude"),
                ..Default::default()
            }
            .label(),
            "client.rs, edited by Claude, not reviewed"
        );
        assert_eq!(
            TabAccessibility {
                name: "main.rs",
                detail: Some("src"),
                indicator: Some(TabIndicator::AgentEditing),
                ..Default::default()
            }
            .label(),
            "main.rs, src, being edited by an agent"
        );
        assert_eq!(
            TabAccessibility {
                name: "README.md",
                preview: true,
                ..Default::default()
            }
            .label(),
            "README.md, preview"
        );
        assert_eq!(
            TabAccessibility {
                name: "retry.rs",
                indicator: Some(TabIndicator::Modified),
                has_errors: true,
                ..Default::default()
            }
            .label(),
            "retry.rs, modified, has errors"
        );
    }

    #[test]
    fn preview_states_cover_the_card_row() {
        assert_eq!(EditorTabPreviewState::ALL.len(), 10);
        assert_eq!(
            EditorTabPreviewState::AgentPendingReview.accessibility_label(),
            "policy.rs, edited by Claude, not reviewed"
        );
        assert_eq!(
            EditorTabPreviewState::SameName.accessibility_label(),
            "mod.rs, http"
        );
    }
}
