use agent_spi::{SessionDirectory, SessionDirectoryEvent, SessionTarget};
use gpui::{
    App, Context, Entity, IntoElement, ParentElement, PathBuilder, Render, Role, SharedString,
    Subscription, Window, canvas, div, point, px,
};
use theme::ActiveTheme as _;
use ui::{AgentAvatar, AgentAvatarSize, StatusGlyph, StatusGlyphKind, Tooltip, prelude::*};

use crate::session::AgentStore;

use super::model::{
    self, OVERFLOW_CHIP_PX, RAIL_AVATAR_PX, RAIL_SLOT_PX, RAIL_WIDTH_PX, SessionMark, UsageTone,
};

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
                let (queued, updated_at) = store
                    .as_ref()
                    .map(|store| {
                        let store = store.read(cx);
                        let queued = store
                            .loaded_session(summary.handle.0.as_ref())
                            .is_some_and(|session| {
                                let session = session.read(cx);
                                !session.is_working() && !session.queue().is_empty()
                            });
                        let updated_at = store
                            .sessions_metadata()
                            .find(|metadata| metadata.id == summary.handle.0.as_ref())
                            .map(|metadata| metadata.updated_at)
                            .unwrap_or(0);
                        (queued, updated_at)
                    })
                    .unwrap_or((false, 0));
                model::RailEntry {
                    handle: summary.handle,
                    provider: summary.provider,
                    title: summary.title,
                    phase: summary.phase,
                    pending_review: summary.pending_review,
                    finished_while_away: summary.finished_while_away,
                    queued,
                    updated_at,
                }
            })
            .collect();
        let (visible, overflow) = model::arrange_rail(entries);
        let directory = self.directory.clone();
        let moon = cx.theme().moon().clone();
        let colors = cx.theme().colors().clone();
        let usage = usage_snapshot(window, cx);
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
                let mark = model::avatar_state(
                    &entry.phase,
                    entry.pending_review,
                    entry.finished_while_away,
                    entry.queued,
                );
                let logo = model::provider_logo(&entry.provider, cx);
                let pending = entry.pending_review;
                v_flex()
                    .id(SharedString::from(format!(
                        "orbit-session-{}",
                        entry.handle.0
                    )))
                    .relative()
                    .w(px(RAIL_SLOT_PX))
                    .h(px(RAIL_SLOT_PX))
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(selected, |slot| slot.bg(colors.element_selected))
                    .child(session_avatar(
                        SharedString::from(format!("orbit-avatar-{}", entry.handle.0)),
                        entry.title.clone(),
                        Some(logo),
                        px(RAIL_AVATAR_PX),
                        mark,
                        selected,
                        cx,
                    ))
                    .when(pending > 0, |slot| {
                        slot.child(review_badge(pending, moon.accent_agent_text))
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
                    .h(px(OVERFLOW_CHIP_PX))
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
            .child(usage_ring(usage, cx))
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

struct UsageSnapshot {
    quota: Option<f32>,
    quota_label: Option<String>,
    context: Option<agent_spi::ContextSnapshot>,
}

fn usage_snapshot(window: &Window, cx: &App) -> UsageSnapshot {
    let store = AgentStore::try_global(cx);
    let (quota, quota_label) = store
        .as_ref()
        .and_then(|store| fullest_quota(store.read(cx), cx))
        .map(|(fraction, label)| (Some(fraction), Some(label)))
        .unwrap_or((None, None));
    let context = focused_context(window, cx);
    UsageSnapshot {
        quota,
        quota_label,
        context,
    }
}

fn fullest_quota(store: &AgentStore, cx: &App) -> Option<(f32, String)> {
    let mut fullest: Option<(f32, String)> = None;
    for kind in agent_spi::agent_registry(cx).profile_ids() {
        let Some(usage) = store
            .plan_usage(&kind)
            .and_then(|state| state.usage.as_ref())
        else {
            continue;
        };
        for window in &usage.windows {
            let fraction = window.used_fraction.clamp(0.0, 1.0);
            let replace = fullest
                .as_ref()
                .is_none_or(|(current, _)| fraction > *current);
            if replace {
                fullest = Some((fraction, window.label.clone()));
            }
        }
    }
    fullest
}

fn focused_context(window: &Window, cx: &App) -> Option<agent_spi::ContextSnapshot> {
    let id = super::focused_session_id(window, cx)?;
    let store = AgentStore::try_global(cx)?;
    let session = store.read(cx).loaded_session(&id)?;
    session.read(cx).metadata().context
}

fn usage_ring(usage: UsageSnapshot, cx: &App) -> impl IntoElement {
    let context_fraction = usage
        .context
        .and_then(|snapshot| snapshot.fraction())
        .map(|fraction| fraction as f32);
    let arc = model::displayed_usage_arc(usage.quota, context_fraction);
    let fill = model::usage_arc_fraction(arc);
    let tone = model::usage_tone(fill);
    let theme = cx.theme();
    let arc_color = match tone {
        UsageTone::Calm => theme.colors().text_muted,
        UsageTone::Warning => theme.status().warning,
        UsageTone::Danger => theme.status().error,
    };
    let track = theme.colors().text_muted.opacity(0.3);
    let label = model::usage_tooltip(usage.context, usage.quota, usage.quota_label.as_deref());
    div()
        .id("orbit-usage")
        .role(Role::Image)
        .aria_label(SharedString::from(label.clone()))
        .tooltip(Tooltip::text(label))
        .size(px(20.))
        .child(canvas(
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
                arc_path(fill, arc_color);
            },
        ))
}

pub(super) fn review_badge(count: usize, color: impl Into<gpui::Hsla>) -> impl IntoElement {
    let color = color.into();
    h_flex()
        .absolute()
        .top(px(0.))
        .right(px(0.))
        .items_center()
        .child(StatusGlyph::new(StatusGlyphKind::AgentUnreviewed).size(px(8.)))
        .child(
            div()
                .text_size(px(9.))
                .text_color(color)
                .child(count.to_string()),
        )
}

pub(super) fn session_avatar(
    id: impl Into<gpui::ElementId>,
    name: impl Into<SharedString>,
    logo: Option<ui::IconName>,
    size: gpui::Pixels,
    mark: SessionMark,
    focused: bool,
    cx: &App,
) -> gpui::AnyElement {
    let id = id.into();
    let name = name.into();
    let colors = cx.theme().colors().clone();
    let status = cx.theme().status().clone();
    match mark {
        SessionMark::Avatar(state) => AgentAvatar::new(id, name)
            .provider_icon(logo)
            .size(AgentAvatarSize::Custom(size))
            .state(state)
            .focused_session(focused)
            .into_any_element(),
        SessionMark::SignIn => div()
            .id(id.clone())
            .relative()
            .tooltip(Tooltip::text("Sign in"))
            .child(
                AgentAvatar::new(
                    gpui::ElementId::NamedChild(
                        std::sync::Arc::new(id),
                        SharedString::from("glyph"),
                    ),
                    name,
                )
                    .provider_icon(logo)
                    .size(AgentAvatarSize::Custom(size))
                    .state(ui::AgentAvatarState::Idle)
                    .focused_session(focused),
            )
            .child(
                div().absolute().bottom(px(0.)).right(px(0.)).child(
                    StatusGlyph::new(StatusGlyphKind::WarningTriangle)
                        .size(px(10.))
                        .color(status.warning),
                ),
            )
            .into_any_element(),
        SessionMark::Offline | SessionMark::Restricted => {
            let glyph = f32::from(size) * 0.56;
            div()
                .size(size)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .border_1()
                .border_color(colors.text_disabled)
                .child(match logo {
                    Some(icon) => Icon::new(icon)
                        .size(IconSize::Custom(rems_from_px(glyph)))
                        .color(Color::Disabled)
                        .into_any_element(),
                    None => Label::new(name)
                        .size(LabelSize::Custom(rems_from_px(glyph * 0.72)))
                        .color(Color::Disabled)
                        .into_any_element(),
                })
                .into_any_element()
        }
    }
}
