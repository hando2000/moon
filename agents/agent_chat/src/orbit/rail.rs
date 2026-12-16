use agent_spi::{SessionDirectory, SessionDirectoryEvent, SessionTarget};
use gpui::{
    App, Context, Entity, IntoElement, ParentElement, PathBuilder, Render, SharedString,
    Subscription, Window, canvas, div, point, px,
};
use theme::ActiveTheme as _;
use ui::{AgentAvatar, AgentAvatarSize, prelude::*};

use crate::session::AgentStore;

use super::model::{self, RAIL_AVATAR_PX, RAIL_SLOT_PX, RAIL_WIDTH_PX, UsageTone};

pub(crate) struct OrbitRail {
    directory: Entity<SessionDirectory>,
    _subscription: Subscription,
}

impl OrbitRail {
    pub(crate) fn new(directory: Entity<SessionDirectory>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(
            &directory,
            |_rail, _directory, _event: &SessionDirectoryEvent, cx| {
                cx.notify();
            },
        );
        Self {
            directory,
            _subscription: subscription,
        }
    }
}

impl Render for OrbitRail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = super::focused_session_id(window, cx);
        let store = AgentStore::try_global(cx);
        let summaries = self.directory.read(cx).0.sessions(cx);
        let entries = summaries
            .into_iter()
            .map(|summary| {
                let queued = store.as_ref().is_some_and(|store| {
                    store
                        .read(cx)
                        .loaded_session(summary.handle.0.as_ref())
                        .is_some_and(|session| {
                            let session = session.read(cx);
                            !session.is_working() && !session.queue().is_empty()
                        })
                });
                model::RailEntry {
                    handle: summary.handle,
                    provider: summary.provider,
                    title: summary.title,
                    phase: summary.phase,
                    pending_review: summary.pending_review,
                    finished_while_away: summary.finished_while_away,
                    queued,
                }
            })
            .collect();
        let (visible, overflow) = model::arrange_rail(entries);
        let directory = self.directory.clone();
        let moon = cx.theme().moon().clone();
        let colors = cx.theme().colors().clone();
        let fraction = usage_fraction(cx);
        v_flex()
            .id("orbit-rail")
            .size_full()
            .w(px(RAIL_WIDTH_PX))
            .items_center()
            .py(px(6.))
            .gap(px(4.))
            .bg(colors.status_bar_background)
            .children(visible.into_iter().map(|entry| {
                let directory = directory.clone();
                let handle = entry.handle.clone();
                let selected = focused.as_deref() == Some(entry.handle.0.as_ref());
                let state = model::avatar_state(
                    &entry.phase,
                    entry.pending_review,
                    entry.finished_while_away,
                    entry.queued,
                );
                let logo = model::provider_logo(&entry.provider, cx);
                v_flex()
                    .id(SharedString::from(format!(
                        "orbit-session-{}",
                        entry.handle.0
                    )))
                    .w(px(RAIL_SLOT_PX))
                    .h(px(RAIL_SLOT_PX))
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(selected, |slot| slot.bg(colors.element_selected))
                    .child(
                        AgentAvatar::new(
                            SharedString::from(format!("orbit-avatar-{}", entry.handle.0)),
                            entry.title.clone(),
                        )
                        .provider_icon(Some(logo))
                        .size(AgentAvatarSize::Custom(px(RAIL_AVATAR_PX)))
                        .state(state)
                        .focused_session(selected),
                    )
                    .when(entry.pending_review > 0, |slot| {
                        slot.child(
                            div()
                                .text_size(px(9.))
                                .text_color(moon.accent_agent_text)
                                .child(entry.pending_review.to_string()),
                        )
                    })
                    .on_click(move |_event, window, cx| {
                        let api = directory.read(cx).0.clone();
                        api.focus(SessionTarget::Session(handle.clone()), window, cx);
                    })
            }))
            .children((!overflow.is_empty()).then(|| {
                let directory = directory.clone();
                let hidden = overflow;
                let count = hidden.len();
                div()
                    .id("orbit-rail-overflow")
                    .w(px(RAIL_SLOT_PX))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(colors.text_muted)
                    .child(format!("+{count}"))
                    .on_click(move |_event, window, cx| {
                        let Some(next) = hidden.first() else {
                            return;
                        };
                        let handle = next.handle.clone();
                        let api = directory.read(cx).0.clone();
                        api.focus(SessionTarget::Session(handle), window, cx);
                    })
            }))
            .child(div().flex_1())
            .child(new_session_button(colors.text_muted))
            .child(usage_ring(fraction, cx))
    }
}

fn new_session_button(color: impl Into<gpui::Hsla> + Copy) -> impl IntoElement {
    let color = color.into();
    div()
        .id("orbit-new-session")
        .w(px(RAIL_SLOT_PX))
        .h(px(RAIL_SLOT_PX))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(16.))
        .text_color(color)
        .child("+")
        .on_click(|_event, window, cx| {
            super::with_workspace(window, cx, |workspace, window, cx| {
                super::open_new_session(workspace, window, cx);
            });
        })
}

fn usage_fraction(cx: &App) -> Option<f32> {
    let store = AgentStore::try_global(cx)?;
    let store = store.read(cx);
    agent_spi::agent_registry(cx)
        .profile_ids()
        .into_iter()
        .filter_map(|kind| {
            store
                .plan_usage(&kind)
                .and_then(|state| state.usage.as_ref())
                .and_then(|usage| usage.used_fraction())
        })
        .reduce(f32::max)
}

fn usage_ring(fraction: Option<f32>, cx: &App) -> impl IntoElement {
    let tone = model::usage_tone(fraction.unwrap_or(0.0));
    let theme = cx.theme();
    let arc = match tone {
        UsageTone::Calm => theme.colors().text_muted,
        UsageTone::Warning => theme.status().warning,
        UsageTone::Danger => theme.status().error,
    };
    let track = theme.colors().text_muted.opacity(0.3);
    let fill = fraction.unwrap_or(0.0).clamp(0.0, 1.0);
    div().id("orbit-usage").size(px(20.)).child(canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let center = bounds.center();
            let mut arc_path = |fraction: f32, color| {
                if fraction <= 0.0 {
                    return;
                }
                let steps = (48.0 * fraction).ceil().max(2.0) as usize;
                let mut path = PathBuilder::stroke(px(1.6));
                for step in 0..=steps {
                    let angle = -std::f32::consts::FRAC_PI_2
                        + std::f32::consts::TAU * fraction * step as f32 / steps as f32;
                    let point = point(
                        center.x + px(8.0 * angle.cos()),
                        center.y + px(8.0 * angle.sin()),
                    );
                    if step == 0 {
                        path.move_to(point);
                    } else {
                        path.line_to(point);
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            };
            arc_path(1.0, track);
            arc_path(fill, arc);
        },
    ))
}
