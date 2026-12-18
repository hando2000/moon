use std::{
    cell::RefCell, cmp::Ordering, collections::BTreeMap, ops::Range, rc::Rc, time::Duration,
};

use gpui::{
    AnyElement, App, Bounds, Context, Entity, Hsla, Pixels, SharedString, Subscription, Window,
    fill, point, px, size,
};
use language::Buffer;
use text::Anchor;
use theme::ActiveTheme;
use ui::MoonDuration;

use crate::{
    DisplayRow, Editor, EditorMode, EditorSnapshot, RowExt, SelectionEffects,
    display_map::ToDisplayPoint, scroll::ScrollPixelOffset,
};

pub const AGENT_CURSOR_LIFETIME: Duration = Duration::from_millis(1500);

pub struct AgentCursorLabel {
    pub anchor: Anchor,
    pub name: SharedString,
    pub at: std::time::Instant,
}

pub trait ExternalHunkSource: 'static {
    fn agent_cursor(&self, _buffer: &Entity<Buffer>, _cx: &App) -> Option<AgentCursorLabel> {
        None
    }

    fn hunks_in(
        &self,
        buffer: &Entity<Buffer>,
        range: Range<Anchor>,
        cx: &App,
    ) -> Vec<ExternalHunk>;
    fn render_controls(
        &self,
        hunk: &ExternalHunk,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement>;
}

#[derive(Clone, Debug)]
pub struct HunkStyle {
    pub rail_color_token: SharedString,
    pub background_color_token: SharedString,
    pub fade: f32,
    /// Multiplier for `accent.agent.glow` while the agent is writing. `0` means no glow.
    /// Accept and reject fade this to `0` and do not glow.
    pub glow: f32,
}

#[derive(Clone, Debug)]
pub struct ExternalHunk {
    pub range: Range<Anchor>,
    pub style: HunkStyle,
    pub key_context: &'static str,
}

/// Git markers stay in the gutter. The agent rail is a separate 2px strip on that gutter's inner edge.
pub const AGENT_RAIL_WIDTH: Pixels = px(2.0);
pub const AGENT_GLOW_WIDTH: Pixels = px(6.0);
pub const AGENT_HUNK_KEY_CONTEXT: &str = "agent_hunk";
pub const AGENT_RAIL_TOKEN: &str = "diff.agent";
pub const AGENT_BACKGROUND_TOKEN: &str = "diff.agent.bg";
pub const AGENT_GLOW_TOKEN: &str = "accent.agent.glow";

pub fn accept_fade(reduce_motion: bool) -> Duration {
    if reduce_motion {
        MoonDuration::REDUCED_CROSSFADE
    } else {
        MoonDuration::SLOW
    }
}

pub fn reject_fade(reduce_motion: bool) -> Duration {
    if reduce_motion {
        MoonDuration::REDUCED_CROSSFADE
    } else {
        MoonDuration::SMOOTH
    }
}

/// Harvest glow (B-05). Holds at full token strength for 400ms, then eases to 0 over 800ms
/// with `ease.tide`. Reduce motion holds an absolute alpha of 0.12 for 1.2s and then turns off,
/// with no interpolation. The returned value multiplies the token alpha, so `1` paints the token
/// as authored and `0.12 / token_alpha` paints 12%.
pub fn harvest_glow_alpha(elapsed: Duration, reduce_motion: bool, token_alpha: f32) -> f32 {
    const HOLD: Duration = Duration::from_millis(400);
    const FADE: Duration = Duration::from_millis(800);
    const REDUCED_FOR: Duration = Duration::from_millis(1200);
    const REDUCED_ALPHA: f32 = 0.12;
    if reduce_motion {
        if elapsed < REDUCED_FOR && token_alpha > 0.0 {
            (REDUCED_ALPHA / token_alpha).clamp(0.0, 1.0)
        } else {
            0.0
        }
    } else if elapsed <= HOLD {
        1.0
    } else if elapsed >= HOLD + FADE {
        0.0
    } else {
        let progress = (elapsed.as_secs_f32() - HOLD.as_secs_f32()) / FADE.as_secs_f32();
        1.0 - ui::MoonEasing::Tide.curve()(progress.clamp(0.0, 1.0))
    }
}

/// Alpha of a hunk that is fading out. `1` at the start, `0` once `duration` has elapsed.
pub fn visible_alpha(elapsed: Duration, duration: Duration, reduce_motion: bool) -> f32 {
    if duration.is_zero() {
        return 0.0;
    }
    let progress = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    if progress <= 0.0 {
        return 1.0;
    }
    if progress >= 1.0 {
        return 0.0;
    }
    let eased = if reduce_motion {
        progress
    } else {
        ui::MoonEasing::Moonset.curve()(progress)
    };
    1.0 - eased
}

pub fn cursor_inside(
    cursor: &Anchor,
    range: &Range<Anchor>,
    buffer: &text::BufferSnapshot,
) -> bool {
    if cursor.buffer_id != range.start.buffer_id {
        return false;
    }
    let at_or_after_start = cursor.cmp(&range.start, buffer) != Ordering::Less;
    let before_end = if range.start.cmp(&range.end, buffer) == Ordering::Equal {
        cursor.cmp(&range.end, buffer) == Ordering::Equal
    } else {
        cursor.cmp(&range.end, buffer) == Ordering::Less
    };
    at_or_after_start && before_end
}

#[derive(Default)]
pub(crate) struct HunkSources {
    next_id: u64,
    sources: Rc<RefCell<BTreeMap<u64, Rc<dyn ExternalHunkSource>>>>,
}

impl HunkSources {
    fn insert(&mut self, source: Rc<dyn ExternalHunkSource>) -> Subscription {
        let id = self.next_id;
        self.next_id += 1;
        self.sources.borrow_mut().insert(id, source);
        let sources = Rc::downgrade(&self.sources);
        Subscription::new(move || {
            if let Some(sources) = sources.upgrade() {
                sources.borrow_mut().remove(&id);
            }
        })
    }
}

impl Editor {
    pub fn add_external_hunk_source(
        &mut self,
        source: Rc<dyn ExternalHunkSource>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let subscription = self.external_hunk_sources.insert(source);
        cx.notify();
        subscription
    }

    pub fn external_hunk_sources(&self) -> Vec<Rc<dyn ExternalHunkSource>> {
        self.external_hunk_sources
            .sources
            .borrow()
            .values()
            .cloned()
            .collect()
    }

    pub fn anchor_at_cursor(&self, cx: &App) -> Option<Anchor> {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        snapshot
            .anchor_to_buffer_anchor(self.selections.newest_anchor().head())
            .map(|(anchor, _)| anchor)
    }

    pub fn select_buffer_range(
        &mut self,
        range: Range<Anchor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        let Some(range) = snapshot.anchor_range_in_buffer(range) else {
            return;
        };
        self.change_selections(SelectionEffects::default(), window, cx, |selections| {
            selections.select_anchor_ranges([range]);
        });
    }
}

thread_local! {
    static ON_PRESENTED: RefCell<Option<Rc<dyn Fn(&Range<Anchor>)>>> = const { RefCell::new(None) };
}

/// Called from layout once a hunk has passed the visible-row filter and is in the paint list.
/// Key-context queries do not call this.
pub fn set_hunk_presented_hook(hook: Option<Rc<dyn Fn(&Range<Anchor>)>>) {
    ON_PRESENTED.with(|slot| *slot.borrow_mut() = hook);
}

fn notify_presented(range: &Range<Anchor>) {
    ON_PRESENTED.with(|slot| {
        if let Some(hook) = slot.borrow().as_ref() {
            hook(range);
        }
    });
}

pub(crate) fn extend_key_context(editor: &Editor, key_context: &mut gpui::KeyContext, cx: &App) {
    let Some(cursor) = editor.anchor_at_cursor(cx) else {
        return;
    };
    let Some(buffer) = editor.buffer.read(cx).buffer(cursor.buffer_id) else {
        return;
    };
    let text_snapshot = buffer.read(cx).text_snapshot();
    let range = Anchor::min_max_range_for_buffer(cursor.buffer_id);
    for source in editor.external_hunk_sources() {
        for hunk in source.hunks_in(&buffer, range.clone(), cx) {
            if hunk.key_context.is_empty() {
                continue;
            }
            if cursor_inside(&cursor, &hunk.range, &text_snapshot) {
                key_context.add(hunk.key_context);
                return;
            }
        }
    }
}

pub(crate) struct ExternalHunkPaint {
    pub origin_y: Pixels,
    pub height: Pixels,
    pub rail: Hsla,
    pub background: Hsla,
    pub glow: Option<Hsla>,
    pub controls: Option<AnyElement>,
}

pub(crate) fn layout_external_hunks(
    editor: &Entity<Editor>,
    snapshot: &EditorSnapshot,
    visible_rows: Range<DisplayRow>,
    line_height: Pixels,
    text_bounds: Bounds<Pixels>,
    scroll_pixel_position: gpui::Point<ScrollPixelOffset>,
    right_margin: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Vec<ExternalHunkPaint> {
    if matches!(editor.read(cx).mode(), EditorMode::Minimap { .. }) {
        return Vec::new();
    }
    let sources = editor.read(cx).external_hunk_sources();
    if sources.is_empty() {
        return Vec::new();
    }
    let cursor_row = editor
        .read(cx)
        .selections
        .newest_anchor()
        .head()
        .to_display_point(&snapshot.display_snapshot)
        .row();
    let buffers: Vec<_> = editor
        .read(cx)
        .buffer()
        .read(cx)
        .all_buffers_iter()
        .collect();

    let mut hunks = Vec::new();
    for buffer in &buffers {
        let buffer_id = buffer.read(cx).remote_id();
        let range = Anchor::min_max_range_for_buffer(buffer_id);
        for source in &sources {
            for hunk in source.hunks_in(buffer, range.clone(), cx) {
                hunks.push((Rc::clone(source), hunk));
            }
        }
    }

    let mut painted = Vec::new();
    let mut animating = false;
    for (source, hunk) in hunks {
        let Some(multi_range) = snapshot
            .buffer_snapshot()
            .anchor_range_in_buffer(hunk.range.clone())
        else {
            continue;
        };
        let start_display = multi_range
            .start
            .to_display_point(&snapshot.display_snapshot);
        let end_display = multi_range.end.to_display_point(&snapshot.display_snapshot);
        let start_row = start_display.row();
        let mut end_row = end_display.row();
        if end_display.column() == 0 && end_row > start_row {
            end_row = end_row.previous_row();
        }
        if end_row < start_row {
            end_row = start_row;
        }
        if end_row < visible_rows.start || start_row >= visible_rows.end {
            continue;
        }
        notify_presented(&hunk.range);
        let paint_start = start_row.max(visible_rows.start);
        let paint_end = end_row.next_row().min(visible_rows.end);
        let row_count = paint_end.0.saturating_sub(paint_start.0).max(1);
        let origin_y = hunk_origin_y(paint_start, line_height, text_bounds, scroll_pixel_position);
        let height = px(f32::from(line_height) * row_count as f32);
        let fade = hunk.style.fade.clamp(0.0, 1.0);
        let rail = resolve_hunk_color(hunk.style.rail_color_token.as_ref(), cx).opacity(fade);
        let background =
            resolve_hunk_color(hunk.style.background_color_token.as_ref(), cx).opacity(fade);
        let glow_alpha = hunk.style.glow.clamp(0.0, 1.0);
        let glow = (glow_alpha > 0.0)
            .then(|| resolve_hunk_color(AGENT_GLOW_TOKEN, cx).opacity(glow_alpha));
        if fade < 1.0 || glow_alpha > 0.0 {
            animating = true;
        }
        let controls = if (start_row..=end_row).contains(&cursor_row) {
            source
                .render_controls(&hunk, window, cx)
                .map(|mut element| {
                    let element_size =
                        element.layout_as_root(size(px(420.0), px(32.0)).into(), window, cx);
                    let x = (text_bounds.right() - right_margin - px(10.0) - element_size.width)
                        .max(text_bounds.left());
                    window.with_absolute_element_offset(point(x, origin_y), |window| {
                        element.prepaint(window, cx);
                    });
                    element
                })
        } else {
            None
        };
        painted.push(ExternalHunkPaint {
            origin_y,
            height,
            rail,
            background,
            glow,
            controls,
        });
    }
    if animating {
        window.request_animation_frame();
    }
    painted
}

fn hunk_origin_y(
    row: DisplayRow,
    line_height: Pixels,
    text_bounds: Bounds<Pixels>,
    scroll_pixel_position: gpui::Point<ScrollPixelOffset>,
) -> Pixels {
    (row.as_f64() * ScrollPixelOffset::from(line_height)
        + ScrollPixelOffset::from(text_bounds.top())
        - scroll_pixel_position.y)
        .into()
}

fn resolve_hunk_color(token: &str, cx: &App) -> Hsla {
    let moon = cx.theme().moon();
    match token {
        AGENT_RAIL_TOKEN => moon.diff_agent,
        AGENT_BACKGROUND_TOKEN => moon.diff_agent_bg,
        AGENT_GLOW_TOKEN => moon.accent_agent_glow,
        "accent.agent" => moon.accent_agent,
        _ => moon.diff_agent,
    }
}

pub(crate) fn paint_external_hunk_backgrounds(
    hunks: &[ExternalHunkPaint],
    text_bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    for hunk in hunks {
        let bounds = Bounds {
            origin: point(text_bounds.left(), hunk.origin_y),
            size: size(text_bounds.size.width, hunk.height),
        };
        if let Some(glow) = hunk.glow {
            window.paint_quad(fill(bounds, glow));
        }
        window.paint_quad(fill(bounds, hunk.background));
    }
}

pub(crate) fn paint_external_hunk_controls(
    hunks: &mut [ExternalHunkPaint],
    window: &mut Window,
    cx: &mut App,
) {
    for hunk in hunks {
        if let Some(mut control) = hunk.controls.take() {
            control.paint(window, cx);
        }
    }
}

pub(crate) fn paint_external_hunk_rails(
    hunks: &[ExternalHunkPaint],
    gutter_bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    for hunk in hunks {
        if let Some(glow) = hunk.glow {
            window.paint_quad(fill(
                Bounds {
                    origin: point(gutter_bounds.right() - AGENT_GLOW_WIDTH, hunk.origin_y),
                    size: size(AGENT_GLOW_WIDTH, hunk.height),
                },
                glow,
            ));
        }
        window.paint_quad(fill(
            Bounds {
                origin: point(gutter_bounds.right() - AGENT_RAIL_WIDTH, hunk.origin_y),
                size: size(AGENT_RAIL_WIDTH, hunk.height),
            },
            hunk.rail,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;

    struct EmptySource;
    impl ExternalHunkSource for EmptySource {
        fn hunks_in(
            &self,
            _buffer: &Entity<Buffer>,
            _range: Range<Anchor>,
            _cx: &App,
        ) -> Vec<ExternalHunk> {
            Vec::new()
        }
        fn render_controls(
            &self,
            _hunk: &ExternalHunk,
            _window: &mut Window,
            _cx: &mut App,
        ) -> Option<AnyElement> {
            None
        }
    }

    #[test]
    fn source_registration_lasts_until_subscription_drops() {
        let mut sources = HunkSources::default();
        let first = sources.insert(Rc::new(EmptySource));
        let second = sources.insert(Rc::new(EmptySource));
        assert_eq!(sources.sources.borrow().len(), 2);
        drop(first);
        assert_eq!(sources.sources.borrow().len(), 1);
        drop(second);
        assert!(sources.sources.borrow().is_empty());
    }

    #[test]
    fn subscription_can_outlive_sources() {
        let subscription = HunkSources::default().insert(Rc::new(EmptySource));
        drop(subscription);
    }

    #[test]
    fn agent_rail_is_two_pixels_on_the_inner_edge() {
        assert_eq!(AGENT_RAIL_WIDTH, px(2.0));
        assert_eq!(AGENT_HUNK_KEY_CONTEXT, "agent_hunk");
        assert_eq!(accept_fade(false), Duration::from_millis(400));
        assert_eq!(reject_fade(false), Duration::from_millis(240));
        assert_eq!(accept_fade(true), Duration::from_millis(120));
        assert_eq!(reject_fade(true), Duration::from_millis(120));
    }

    #[test]
    fn fade_starts_opaque_and_ends_clear() {
        let duration = Duration::from_millis(400);
        assert_eq!(visible_alpha(Duration::ZERO, duration, false), 1.0);
        assert_eq!(visible_alpha(duration, duration, false), 0.0);
        assert_eq!(
            visible_alpha(duration + Duration::from_millis(50), duration, false),
            0.0
        );
        let midpoint = visible_alpha(Duration::from_millis(200), duration, false);
        assert!(midpoint > 0.0 && midpoint < 1.0, "midpoint {midpoint}");
        assert_eq!(
            visible_alpha(Duration::from_millis(60), Duration::from_millis(120), true),
            0.5
        );
    }

    #[test]
    fn harvest_glow_holds_then_ebbs_on_tide() {
        assert_eq!(harvest_glow_alpha(Duration::ZERO, false, 1.0), 1.0);
        assert_eq!(
            harvest_glow_alpha(Duration::from_millis(400), false, 1.0),
            1.0
        );
        assert_eq!(
            harvest_glow_alpha(Duration::from_millis(1200), false, 1.0),
            0.0
        );
        let quarter = harvest_glow_alpha(Duration::from_millis(600), false, 1.0);
        let eased = 1.0 - ui::MoonEasing::Tide.curve()(0.25);
        assert!(
            (quarter - eased).abs() < 1e-4,
            "quarter {quarter} eased {eased}"
        );
        assert!(
            quarter > 0.75,
            "tide starts slower than a linear fade, got {quarter}"
        );
        let reduced = harvest_glow_alpha(Duration::ZERO, true, 0.28);
        assert!((reduced - (0.12 / 0.28)).abs() < 1e-4, "reduced {reduced}");
        assert_eq!(
            harvest_glow_alpha(Duration::from_millis(1199), true, 0.28),
            reduced
        );
        assert_eq!(
            harvest_glow_alpha(Duration::from_millis(1200), true, 0.28),
            0.0
        );
        assert_eq!(harvest_glow_alpha(Duration::ZERO, true, 0.0), 0.0);
    }

    #[gpui::test]
    fn cursor_inside_includes_the_start_and_a_point_hunk(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let buffer = cx.new(|cx| language::Buffer::local("hello", cx));
            let snapshot = buffer.read(cx).text_snapshot();
            let start = snapshot.anchor_before(0);
            let end = snapshot.anchor_before(5);
            let range = start..end;
            assert!(cursor_inside(&start, &range, &snapshot));
            assert!(cursor_inside(&snapshot.anchor_before(4), &range, &snapshot));
            assert!(!cursor_inside(&end, &range, &snapshot));
            let point = start..start;
            assert!(cursor_inside(&start, &point, &snapshot));
            assert!(!cursor_inside(
                &snapshot.anchor_before(1),
                &point,
                &snapshot
            ));
        });
    }
}
