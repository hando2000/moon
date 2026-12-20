use std::{cell::RefCell, rc::Rc, time::Duration, time::Instant};

use gpui::{
    Axis, Bounds, BoxShadow, Corners, Hsla, IntoElement, canvas, fill, linear_color_stop,
    linear_gradient, point, size,
};

use crate::MoonDuration;
use crate::prelude::*;

/// Inset of the terminator underline from both edges of the active tab (05 A-11).
pub const TERMINATOR_INSET: Pixels = px(12.);
pub const TERMINATOR_HEIGHT: Pixels = px(2.);
/// Fraction of the underline, measured from the right, that fades to transparent ("dark edge").
const TERMINATOR_DARK_EDGE: f32 = 0.15;

/// Timing of an indicator that slides between anchors: the leading edge arrives first and
/// the trailing edge follows, so the indicator stretches and contracts like an inchworm
/// (05 B-08). Equal durations give a plain slide.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlideMotion {
    pub leading: Duration,
    pub trailing: Duration,
    pub reduced: bool,
}

impl SlideMotion {
    /// Terminator tab underline: leading edge 160ms, trailing edge 240ms.
    pub fn terminator(reduced: bool) -> Self {
        Self {
            leading: MoonDuration::SWIFT,
            trailing: MoonDuration::SMOOTH,
            reduced,
        }
    }

    /// Activity bar selection bar: both edges 240ms.
    pub fn selection_bar(reduced: bool) -> Self {
        Self {
            leading: MoonDuration::SMOOTH,
            trailing: MoonDuration::SMOOTH,
            reduced,
        }
    }

    fn total(&self) -> Duration {
        if self.reduced {
            MoonDuration::REDUCED_CROSSFADE
        } else {
            self.leading.max(self.trailing)
        }
    }
}

/// Positions of a sliding segment's two edges along one axis, `elapsed` after it left
/// `from` for `to`. The edge facing the direction of travel uses `leading`.
pub fn slide_edges(
    from: (f32, f32),
    to: (f32, f32),
    elapsed: Duration,
    leading: Duration,
    trailing: Duration,
) -> (f32, f32) {
    let forward = to.0 > from.0 || (to.0 == from.0 && to.1 >= from.1);
    let (start_duration, end_duration) = if forward {
        (trailing, leading)
    } else {
        (leading, trailing)
    };
    let start_progress = crate::moon_ease_progress(elapsed, start_duration);
    let end_progress = crate::moon_ease_progress(elapsed, end_duration);
    (
        from.0 + (to.0 - from.0) * start_progress,
        from.1 + (to.1 - from.1) * end_progress,
    )
}

/// Opacity of the Reduce Motion crossfade at the new position.
pub fn reduced_fade_opacity(elapsed: Duration) -> f32 {
    (elapsed.as_secs_f32() / MoonDuration::REDUCED_CROSSFADE.as_secs_f32()).clamp(0.0, 1.0)
}

struct SlideAnchor {
    key: ElementId,
    bounds: Bounds<Pixels>,
}

struct ShownSegment {
    key: ElementId,
    from: (f32, f32),
    to: (f32, f32),
    started_at: Option<Instant>,
}

impl ShownSegment {
    fn current(&self, now: Instant, motion: SlideMotion) -> ((f32, f32), f32, bool) {
        let Some(started_at) = self.started_at else {
            return (self.to, 1.0, false);
        };
        let elapsed = now.saturating_duration_since(started_at);
        let animating = elapsed < motion.total();
        if motion.reduced {
            return (self.to, reduced_fade_opacity(elapsed), animating);
        }
        let edges = slide_edges(self.from, self.to, elapsed, motion.leading, motion.trailing);
        (edges, 1.0, animating)
    }
}

#[derive(Default)]
struct SlideTrackState {
    anchor: Option<SlideAnchor>,
    shown: Option<ShownSegment>,
}

/// Where a sliding indicator is drawn this frame, in window coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedSlide {
    /// Bounds of the element the indicator belongs to.
    pub anchor_bounds: Bounds<Pixels>,
    /// Start edge along the slide axis (left or top).
    pub start: Pixels,
    /// End edge along the slide axis (right or bottom).
    pub end: Pixels,
    pub opacity: f32,
    pub animating: bool,
}

/// Shared state between the element an indicator marks (the active tab, the selected
/// activity button) and the single indicator drawn by its container, so that one indicator
/// slides between elements instead of each element drawing its own.
///
/// The marked element renders [`SlideTrack::anchor`], which records its bounds during
/// prepaint; the container's indicator calls [`SlideTrack::resolve`] during paint.
#[derive(Clone, Default)]
pub struct SlideTrack(Rc<RefCell<SlideTrackState>>);

impl SlideTrack {
    pub fn new() -> Self {
        Self::default()
    }

    /// A track that persists across frames for as long as `id` keeps being rendered.
    pub fn keyed(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> Self {
        window
            .use_keyed_state(id, cx, |_, _| SlideTrack::new())
            .read(cx)
            .clone()
    }

    /// An invisible layer covering its parent that marks the parent as the indicator's
    /// target. `key` identifies the target across frames: the indicator slides only when
    /// the key changes, and follows the target directly otherwise (scrolling, resizing).
    pub fn anchor(&self, key: impl Into<ElementId>) -> impl IntoElement {
        let key = key.into();
        let track = self.clone();
        canvas(
            move |bounds, _, _| {
                track.0.borrow_mut().anchor = Some(SlideAnchor { key, bounds });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    /// Consumes this frame's anchor and returns where to draw the indicator.
    pub fn resolve(
        &self,
        axis: Axis,
        container: Bounds<Pixels>,
        motion: SlideMotion,
        now: Instant,
    ) -> Option<ResolvedSlide> {
        let mut state = self.0.borrow_mut();
        let Some(anchor) = state.anchor.take() else {
            state.shown = None;
            return None;
        };
        let (container_start, anchor_start, anchor_end) = match axis {
            Axis::Horizontal => (
                container.origin.x,
                anchor.bounds.left(),
                anchor.bounds.right(),
            ),
            Axis::Vertical => (
                container.origin.y,
                anchor.bounds.top(),
                anchor.bounds.bottom(),
            ),
        };
        let target = (
            f32::from(anchor_start - container_start),
            f32::from(anchor_end - container_start),
        );

        let shown = match state.shown.take() {
            Some(mut shown) if shown.key == anchor.key => {
                if shown.started_at.is_none() {
                    shown.from = target;
                }
                shown.to = target;
                shown
            }
            Some(shown) => {
                let (current, _, _) = shown.current(now, motion);
                ShownSegment {
                    key: anchor.key,
                    from: current,
                    to: target,
                    started_at: Some(now),
                }
            }
            None => ShownSegment {
                key: anchor.key,
                from: target,
                to: target,
                started_at: None,
            },
        };
        let ((start, end), opacity, animating) = shown.current(now, motion);
        let shown = if animating {
            shown
        } else {
            ShownSegment {
                started_at: None,
                from: shown.to,
                ..shown
            }
        };
        state.shown = Some(shown);

        Some(ResolvedSlide {
            anchor_bounds: anchor.bounds,
            start: container_start + px(start),
            end: container_start + px(end),
            opacity,
            animating,
        })
    }
}

/// Color of the terminator underline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminatorVariant {
    /// Active tab in the focused pane: Selene-300 → Selene → transparent, with glow.
    #[default]
    Human,
    /// An agent is editing the active file: the Harvest ramp, with glow.
    Agent,
    /// Active tab in an unfocused pane: flat `text.secondary` @50%, no glow.
    Unfocused,
}

struct TerminatorColors {
    start: Hsla,
    middle: Hsla,
    fades_out: bool,
    glow: Option<Hsla>,
}

impl TerminatorVariant {
    fn colors(self, cx: &App) -> TerminatorColors {
        let moon = cx.theme().moon();
        match self {
            Self::Human => TerminatorColors {
                start: moon.accent_human_hover,
                middle: moon.accent_human,
                fades_out: true,
                glow: Some(moon.accent_human.opacity(0.18)),
            },
            Self::Agent => TerminatorColors {
                start: moon.accent_agent_hover,
                middle: moon.accent_agent,
                fades_out: true,
                glow: Some(moon.accent_agent.opacity(0.18)),
            },
            Self::Unfocused => {
                let flat = cx.theme().colors().text_muted.opacity(0.5);
                TerminatorColors {
                    start: flat,
                    middle: flat,
                    fades_out: false,
                    glow: None,
                }
            }
        }
    }
}

/// The 2px terminator underline of the active editor tab (05 A-11, B-08). It is drawn once
/// per tab bar and slides to the new active tab when the selection changes.
///
/// Place it as the last child of the tab strip's clipping container; mark the active tab
/// with [`crate::Tab::underline_anchor`] using the same [`SlideTrack`].
#[derive(IntoElement)]
pub struct TerminatorUnderline {
    track: SlideTrack,
    variant: TerminatorVariant,
}

impl TerminatorUnderline {
    pub fn new(track: SlideTrack, variant: TerminatorVariant) -> Self {
        Self { track, variant }
    }
}

impl RenderOnce for TerminatorUnderline {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = self.variant.colors(cx);
        let motion = SlideMotion::terminator(cx.reduce_motion());
        let track = self.track;
        canvas(
            |_, _, _| {},
            move |container, _, window, _| {
                let Some(slide) =
                    track.resolve(Axis::Horizontal, container, motion, Instant::now())
                else {
                    return;
                };
                if slide.animating {
                    window.request_animation_frame();
                }
                paint_terminator(window, &slide, container, &colors);
            },
        )
        .absolute()
        .inset_0()
    }
}

fn paint_terminator(
    window: &mut Window,
    slide: &ResolvedSlide,
    container: Bounds<Pixels>,
    colors: &TerminatorColors,
) {
    let left = slide.start + TERMINATOR_INSET;
    let right = slide.end - TERMINATOR_INSET;
    let width = right - left;
    if width <= Pixels::ZERO || slide.opacity <= 0.0 {
        return;
    }
    let bottom = slide.anchor_bounds.bottom().min(container.bottom());
    let bounds = Bounds::new(
        point(left, bottom - TERMINATOR_HEIGHT),
        size(width, TERMINATOR_HEIGHT),
    );
    let radius = TERMINATOR_HEIGHT / 2.;
    let opacity = slide.opacity;

    if let Some(glow) = colors.glow {
        window.paint_drop_shadows(
            bounds,
            Corners::all(radius),
            &[BoxShadow {
                color: glow.opacity(glow.a * opacity),
                offset: point(px(0.), px(-2.)),
                blur_radius: px(4.),
                spread_radius: px(0.),
                inset: false,
            }],
        );
    }

    let start = colors.start.opacity(colors.start.a * opacity);
    let middle = colors.middle.opacity(colors.middle.a * opacity);
    if !colors.fades_out {
        window.paint_quad(fill(bounds, middle).corner_radii(radius));
        return;
    }

    let lit_width = width * (1.0 - TERMINATOR_DARK_EDGE);
    let lit = Bounds::new(bounds.origin, size(lit_width, TERMINATOR_HEIGHT));
    let dark = Bounds::new(
        point(left + lit_width, bounds.origin.y),
        size(width - lit_width, TERMINATOR_HEIGHT),
    );
    window.paint_quad(
        fill(
            lit,
            linear_gradient(
                90.,
                linear_color_stop(start, 0.),
                linear_color_stop(middle, 1.),
            ),
        )
        .corner_radii(Corners {
            top_left: radius,
            bottom_left: radius,
            top_right: Pixels::ZERO,
            bottom_right: Pixels::ZERO,
        }),
    );
    window.paint_quad(
        fill(
            dark,
            linear_gradient(
                90.,
                linear_color_stop(middle, 0.),
                linear_color_stop(middle.opacity(0.), 1.),
            ),
        )
        .corner_radii(Corners {
            top_left: Pixels::ZERO,
            bottom_left: Pixels::ZERO,
            top_right: radius,
            bottom_right: radius,
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slide_edges_start_and_end_at_the_endpoints() {
        let from = (0.0, 100.0);
        let to = (200.0, 260.0);
        let leading = MoonDuration::SWIFT;
        let trailing = MoonDuration::SMOOTH;
        assert_eq!(
            slide_edges(from, to, Duration::ZERO, leading, trailing),
            from
        );
        assert_eq!(slide_edges(from, to, trailing, leading, trailing), to);
    }

    #[test]
    fn slide_edges_lead_with_the_edge_facing_the_direction_of_travel() {
        let leading = MoonDuration::SWIFT;
        let trailing = MoonDuration::SMOOTH;
        let midway = Duration::from_millis(80);

        let (start, end) = slide_edges((0.0, 100.0), (200.0, 300.0), midway, leading, trailing);
        assert!(end - 100.0 > start, "moving right, the right edge leads");

        let (start, end) = slide_edges((200.0, 300.0), (0.0, 100.0), midway, leading, trailing);
        assert!(
            200.0 - start > 300.0 - end,
            "moving left, the left edge leads"
        );

        let (start, end) = slide_edges((200.0, 300.0), (0.0, 100.0), leading, leading, trailing);
        assert_eq!(start, 0.0);
        assert!(end > 100.0, "the trailing edge is still on its way");
    }

    #[test]
    fn reduced_fade_reaches_full_opacity_after_the_crossfade() {
        assert_eq!(reduced_fade_opacity(Duration::ZERO), 0.0);
        assert_eq!(reduced_fade_opacity(Duration::from_millis(60)), 0.5);
        assert_eq!(reduced_fade_opacity(Duration::from_millis(500)), 1.0);
    }

    #[test]
    fn terminator_and_selection_bar_timings_match_the_motion_spec() {
        let terminator = SlideMotion::terminator(false);
        assert_eq!(terminator.leading, Duration::from_millis(160));
        assert_eq!(terminator.trailing, Duration::from_millis(240));
        let selection_bar = SlideMotion::selection_bar(false);
        assert_eq!(selection_bar.leading, Duration::from_millis(240));
        assert_eq!(selection_bar.trailing, Duration::from_millis(240));
        assert_eq!(
            SlideMotion::terminator(true).total(),
            Duration::from_millis(120)
        );
    }

    #[test]
    fn track_slides_only_when_the_anchor_key_changes() {
        let track = SlideTrack::new();
        let container = Bounds::new(point(px(10.), px(0.)), size(px(500.), px(34.)));
        let motion = SlideMotion::terminator(false);
        let anchor = |key: &'static str, left: f32, width: f32| {
            track.0.borrow_mut().anchor = Some(SlideAnchor {
                key: key.into(),
                bounds: Bounds::new(point(px(left), px(0.)), size(px(width), px(34.))),
            });
        };
        let now = Instant::now();

        anchor("first", 10., 100.);
        let slide = track
            .resolve(Axis::Horizontal, container, motion, now)
            .expect("anchored");
        assert_eq!((slide.start, slide.end), (px(10.), px(110.)));
        assert!(!slide.animating, "the first appearance does not slide");

        anchor("first", 40., 100.);
        let slide = track
            .resolve(Axis::Horizontal, container, motion, now)
            .expect("anchored");
        assert_eq!(
            slide.start,
            px(40.),
            "the same tab moving (scroll) is followed"
        );
        assert!(!slide.animating);

        anchor("second", 200., 100.);
        let slide = track
            .resolve(Axis::Horizontal, container, motion, now)
            .expect("anchored");
        assert_eq!(
            slide.start,
            px(40.),
            "a new tab starts from the old position"
        );
        assert!(slide.animating);

        let later = now + Duration::from_millis(300);
        anchor("second", 200., 100.);
        let slide = track
            .resolve(Axis::Horizontal, container, motion, later)
            .expect("anchored");
        assert_eq!((slide.start, slide.end), (px(200.), px(300.)));
        assert!(!slide.animating);

        assert!(
            track
                .resolve(Axis::Horizontal, container, motion, later)
                .is_none(),
            "no anchor this frame, no indicator"
        );
    }
}
