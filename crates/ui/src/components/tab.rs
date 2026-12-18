use gpui::{
    AnyElement, BoxShadow, IntoElement, Stateful, linear_color_stop, linear_gradient, point,
};
use smallvec::SmallVec;

use crate::prelude::*;

/// Matches `workspace::moon_frame::TAB_BAR_HEIGHT` (design 07 §6 / EditorTab).
const TAB_HEIGHT: Pixels = px(34.);
const TAB_SLOT_SIZE: Pixels = px(18.);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TabCloseSide {
    Start,
    End,
}

#[derive(IntoElement, RegisterComponent)]
pub struct Tab {
    div: Stateful<Div>,
    selected: bool,
    /// When true with [`Self::selected`], use the unfocused-pane selection fill.
    inactive: bool,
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
            selected: false,
            inactive: false,
            close_side: TabCloseSide::End,
            start_slot: None,
            end_slot: None,
            children: SmallVec::new(),
        }
    }

    /// Marks selection as belonging to an unfocused pane.
    ///
    /// Selected tabs then use `ghost_selected_inactive` instead of the active
    /// tab background.
    pub fn inactive(mut self, inactive: bool) -> Self {
        self.inactive = inactive;
        self
    }

    pub fn close_side(mut self, close_side: TabCloseSide) -> Self {
        self.close_side = close_side;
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
        let moon = cx.theme().moon();
        let text_color = if self.selected {
            colors.text
        } else {
            colors.text_muted
        };

        let has_end_slot = self.end_slot.is_some();
        let slot_layer = || h_flex().absolute().inset_0().justify_center();
        let slot = h_flex()
            .relative()
            .flex_none()
            .size(TAB_SLOT_SIZE)
            .when_some(self.start_slot, |slot, indicator| {
                slot.child(
                    slot_layer()
                        .when(has_end_slot, |layer| {
                            layer.group_hover("", |style| style.invisible())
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
            .gap(px(8.))
            .children(self.children);

        let focus_ring_color = colors.border_focused;
        let glow_blur = cx.theme().moon_tokens().focus_glow_blur;
        let focus_glow = moon.focus_glow;
        let mut focus_shadows = vec![BoxShadow {
            color: focus_ring_color,
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.),
            inset: false,
        }];
        if glow_blur > px(0.0) {
            focus_shadows.push(BoxShadow {
                color: focus_glow,
                offset: point(px(0.), px(0.)),
                blur_radius: glow_blur,
                spread_radius: px(0.),
                inset: false,
            });
        }

        let terminator = if self.selected {
            Some(
                div()
                    .absolute()
                    .left(px(10.))
                    .right(px(10.))
                    .bottom_0()
                    .h(px(2.))
                    .rounded(px(2.))
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(moon.terminator_dark, 0.0),
                        linear_color_stop(moon.terminator_light, 0.4),
                    )),
            )
        } else {
            None
        };

        self.div
            .group("")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .h(TAB_HEIGHT)
            .px(px(14.))
            .gap(px(8.))
            .text_color(text_color)
            .cursor_pointer()
            .focus_visible(move |style| style.shadow(focus_shadows.clone()))
            .map(|this| {
                if self.selected {
                    if self.inactive {
                        this.bg(moon.ghost_selected_inactive)
                    } else {
                        this.bg(colors.tab_active_background)
                    }
                } else {
                    this.bg(colors.tab_inactive_background)
                        .hover(|style| style.bg(colors.element_hover))
                }
            })
            .map(|this| match self.close_side {
                TabCloseSide::End => this.child(content).child(slot),
                TabCloseSide::Start => this.child(slot).child(content),
            })
            .children(terminator)
    }
}

impl Component for Tab {
    fn scope() -> ComponentScope {
        ComponentScope::Navigation
    }

    fn description() -> &'static str {
        "An editor tab with a terminator underline on the active edge."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .children(vec![example_group_with_title(
                "Variations",
                vec![
                    single_example(
                        "Default",
                        Tab::new("default").child("Default Tab").into_any_element(),
                    ),
                    single_example(
                        "Selected",
                        Tab::new("selected")
                            .toggle_state(true)
                            .child("Selected Tab")
                            .into_any_element(),
                    ),
                    single_example(
                        "Selected Inactive",
                        Tab::new("selected_inactive")
                            .toggle_state(true)
                            .inactive(true)
                            .child("Selected (Unfocused Pane)")
                            .into_any_element(),
                    ),
                ],
            )])
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_heights_match_design_34px() {
        assert_eq!(TAB_HEIGHT, px(34.));
    }
}
