use std::time::{Duration, Instant};

use gpui::AnyElement;

use crate::{
    DisplaySize, DisplayText, LoopBudget, LoopKind, LoopLease, MoonEasing, prelude::*,
};

const EMPTY_STATE_BREATH_CYCLE: Duration = Duration::from_secs(4);

struct EmptyStateBreathState {
    started_at: Instant,
    lease: Option<LoopLease>,
}

/// Opacity for the empty-state illustration: 1 → 0.7 over 4s with tide easing.
pub fn empty_state_breath_opacity(elapsed: Duration) -> f32 {
    let cycle = EMPTY_STATE_BREATH_CYCLE.as_secs_f32().max(0.1);
    let t = (elapsed.as_secs_f32() / cycle) % 1.0;
    let phase = if t <= 0.5 { t * 2.0 } else { (1.0 - t) * 2.0 };
    let eased = (MoonEasing::Tide.curve())(phase);
    1.0 - 0.3 * eased
}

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
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ink = cx.theme().colors().text_muted;
        let line = cx.theme().colors().border;

        let breath_opacity = if cx.reduce_motion() {
            1.0
        } else {
            let state = window.use_keyed_state(
                "empty_state_breath",
                cx,
                |window, cx| EmptyStateBreathState {
                    started_at: Instant::now(),
                    lease: LoopBudget::acquire(window, cx, LoopKind::EmptyStateBreath),
                },
            );
            state.update(cx, |state, cx| {
                if state.lease.is_none() {
                    state.lease = LoopBudget::acquire(window, cx, LoopKind::EmptyStateBreath);
                }
                if let Some(lease) = &state.lease {
                    lease.request_frame_if_due(window);
                    empty_state_breath_opacity(state.started_at.elapsed())
                } else {
                    1.0
                }
            })
        };

        let mark = div()
            .w(px(96.0))
            .h(px(56.0))
            .relative()
            .opacity(breath_opacity)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breath_opacity_starts_at_one_and_dips_mid_cycle() {
        assert!((empty_state_breath_opacity(Duration::ZERO) - 1.0).abs() < 0.01);
        let mid = empty_state_breath_opacity(EMPTY_STATE_BREATH_CYCLE / 2);
        assert!(
            (mid - 0.7).abs() < 0.05,
            "mid-cycle opacity should be ~0.7, got {mid}"
        );
        assert!((empty_state_breath_opacity(EMPTY_STATE_BREATH_CYCLE) - 1.0).abs() < 0.01);
    }
}
