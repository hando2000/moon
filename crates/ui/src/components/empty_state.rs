use gpui::AnyElement;

use crate::{DisplaySize, DisplayText, prelude::*};

/// Moon empty region: 96×56 mark, italic display-md title, body ≤300px, at most one action.
#[derive(IntoElement)]
pub struct EmptyState {
    title: SharedString,
    subtitle: Option<SharedString>,
    action: Option<AnyElement>,
}

impl EmptyState {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            action: None,
        }
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ink = cx.theme().colors().text_muted;
        let line = cx.theme().colors().border;
        let mark = div()
            .w(px(96.0))
            .h(px(56.0))
            .relative()
            .child(
                div()
                    .absolute()
                    .left(px(24.0))
                    .top(px(4.0))
                    .size(px(48.0))
                    .rounded_full()
                    .border_1()
                    .border_color(line),
            )
            .child(
                div()
                    .absolute()
                    .left(px(38.0))
                    .top(px(4.0))
                    .size(px(48.0))
                    .rounded_full()
                    .border_1()
                    .border_color(cx.theme().colors().editor_background),
            )
            .child(
                div()
                    .absolute()
                    .left(px(78.0))
                    .top(px(16.0))
                    .size(px(3.0))
                    .rounded_full()
                    .bg(ink),
            )
            .child(
                div()
                    .absolute()
                    .left(px(86.0))
                    .top(px(28.0))
                    .size(px(2.0))
                    .rounded_full()
                    .bg(ink),
            );

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p(px(40.0))
            .gap_2()
            .child(mark)
            .child(DisplayText::new(self.title).size(DisplaySize::Medium))
            .when_some(self.subtitle, |this, subtitle| {
                this.child(
                    div().max_w(px(300.0)).text_center().child(
                        Label::new(subtitle)
                            .color(Color::Muted)
                            .size(LabelSize::Default),
                    ),
                )
            })
            .children(self.action)
    }
}
