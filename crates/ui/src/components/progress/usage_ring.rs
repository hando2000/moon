use std::f32::consts::{FRAC_PI_2, TAU};

use documented::Documented;
use gpui::{AnyView, ClickEvent, Hsla, PathBuilder, Role, canvas, point};

use crate::prelude::*;

/// Canonical threshold where [`UsageRing`] switches to warning tone with a center ▲ glyph (BR-23).
pub const USAGE_RING_WARNING_THRESHOLD: f32 = 0.75;
/// Canonical threshold where [`UsageRing`] switches to danger tone.
pub const USAGE_RING_DANGER_THRESHOLD: f32 = 0.90;
/// Threshold at which compact (14px / 16px) rings display an adjacent numeric percentage (07 §11).
pub const USAGE_RING_INLINE_PERCENT_THRESHOLD: f32 = 0.50;

/// Canonical diameters and stroke widths for [`UsageRing`] (05 A-25 & 07 §11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageRingSize {
    /// 14px diameter, 2px stroke (composer, status bar).
    Sm14,
    /// 16px diameter, 2px stroke (Orbit header).
    #[default]
    Compact16,
    /// 20px diameter, 2.5px stroke.
    Md20,
    /// 32px diameter, 3px stroke (shows centered `%` or `▲`).
    Lg32,
}

impl UsageRingSize {
    /// Outer diameter in pixels.
    pub fn diameter(self) -> Pixels {
        match self {
            Self::Sm14 => px(14.0),
            Self::Compact16 => px(16.0),
            Self::Md20 => px(20.0),
            Self::Lg32 => px(32.0),
        }
    }

    /// Ring stroke width in pixels.
    pub fn stroke_width(self) -> Pixels {
        match self {
            Self::Sm14 | Self::Compact16 => px(2.0),
            Self::Md20 => px(2.5),
            Self::Lg32 => px(3.0),
        }
    }

    /// Whether this size uses the compact track style (`@30%`) and optional adjacent percentage.
    pub fn is_compact(self) -> bool {
        matches!(self, Self::Sm14 | Self::Compact16)
    }
}

/// Threshold-derived tone for [`UsageRing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageRingTone {
    /// Below 75% — neutral `text.secondary` (not Selene or Harvest).
    Normal,
    /// 75% to 89% — `status.warning` arc + centered 8px ▲ triangle at every size (BR-23).
    Warning,
    /// 90% and above — `status.error` arc.
    Danger,
}

/// Tokenized circular resource-usage meter with BR-23 warning triangle at 75–89%.
#[derive(IntoElement, Documented, RegisterComponent)]
pub struct UsageRing {
    id: Option<ElementId>,
    fraction: f32,
    size: UsageRingSize,
    show_percentage: Option<bool>,
    tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView>>,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    aria_label: Option<SharedString>,
}

impl UsageRing {
    /// Creates a new [`UsageRing`] for a usage fraction clamped to `0.0..=1.0`.
    pub fn new(fraction: f32) -> Self {
        Self {
            id: None,
            fraction: fraction.clamp(0.0, 1.0),
            size: UsageRingSize::Compact16,
            show_percentage: None,
            tooltip: None,
            on_click: None,
            aria_label: None,
        }
    }

    /// Classifies a normalized usage fraction into its semantic threshold tone.
    pub fn tone_for_fraction(fraction: f32) -> UsageRingTone {
        let clamped = fraction.clamp(0.0, 1.0);
        if clamped >= USAGE_RING_DANGER_THRESHOLD {
            UsageRingTone::Danger
        } else if clamped >= USAGE_RING_WARNING_THRESHOLD {
            UsageRingTone::Warning
        } else {
            UsageRingTone::Normal
        }
    }

    /// Returns `true` when the BR-23 8px center ▲ warning triangle must be drawn (75–89%).
    pub fn shows_warning_triangle(fraction: f32) -> bool {
        Self::tone_for_fraction(fraction) == UsageRingTone::Warning
    }

    /// Returns `true` when compact sizes should display an adjacent percentage label (`>= 50%`).
    pub fn shows_inline_percentage(size: UsageRingSize, fraction: f32) -> bool {
        size.is_compact() && fraction.clamp(0.0, 1.0) >= USAGE_RING_INLINE_PERCENT_THRESHOLD
    }

    /// Resolves the arc color for the given tone using theme tokens.
    pub fn arc_color(tone: UsageRingTone, cx: &App) -> Hsla {
        match tone {
            UsageRingTone::Normal => cx.theme().colors().text_muted,
            UsageRingTone::Warning => cx.theme().status().warning,
            UsageRingTone::Danger => cx.theme().status().error,
        }
    }

    /// Sets an element identifier (required for tooltips or click handlers).
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Sets the ring size preset.
    pub fn size(mut self, size: UsageRingSize) -> Self {
        self.size = size;
        self
    }

    /// Overrides whether compact rings show an adjacent percentage label.
    pub fn show_percentage(mut self, show: bool) -> Self {
        self.show_percentage = Some(show);
        self
    }

    /// Sets a hover tooltip displaying the resource breakdown.
    pub fn tooltip(mut self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(tooltip));
        self
    }

    /// Attaches a click handler (expanding the hit target to at least 24×24px).
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// Sets the accessible label for this usage meter.
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }
}

fn paint_ring_arc(
    window: &mut Window,
    center: gpui::Point<Pixels>,
    radius: Pixels,
    stroke_width: Pixels,
    fraction: f32,
    color: Hsla,
    rounded_caps: bool,
) {
    if fraction <= 0.0 {
        return;
    }

    let steps = (64.0 * fraction).ceil().max(2.0) as usize;
    let mut path = PathBuilder::stroke(stroke_width);
    for step in 0..=steps {
        let angle = -FRAC_PI_2 + TAU * fraction * (step as f32 / steps as f32);
        let vertex = point(
            center.x + radius * angle.cos(),
            center.y + radius * angle.sin(),
        );
        if step == 0 {
            path.move_to(vertex);
        } else {
            path.line_to(vertex);
        }
    }
    if let Ok(built) = path.build() {
        window.paint_path(built, color);
    }

    if rounded_caps && fraction < 0.999 {
        let cap_radius = stroke_width * 0.5;
        for angle in [-FRAC_PI_2, -FRAC_PI_2 + TAU * fraction] {
            let cap_center = point(
                center.x + radius * angle.cos(),
                center.y + radius * angle.sin(),
            );
            let mut cap = PathBuilder::fill();
            for step in 0..=12 {
                let theta = (step as f32 / 12.0) * TAU;
                let vertex = point(
                    cap_center.x + cap_radius * theta.cos(),
                    cap_center.y + cap_radius * theta.sin(),
                );
                if step == 0 {
                    cap.move_to(vertex);
                } else {
                    cap.line_to(vertex);
                }
            }
            cap.close();
            if let Ok(built) = cap.build() {
                window.paint_path(built, color);
            }
        }
    }
}

fn paint_warning_triangle(window: &mut Window, center: gpui::Point<Pixels>, color: Hsla) {
    // Canonical 8px warning triangle (07 §1.3 & BR-23) at every ring size.
    let half_base = px(4.0);
    let top_offset = px(3.6);
    let bottom_offset = px(3.4);
    let mut triangle = PathBuilder::fill();
    triangle.move_to(point(center.x, center.y - top_offset));
    triangle.line_to(point(center.x + half_base, center.y + bottom_offset));
    triangle.line_to(point(center.x - half_base, center.y + bottom_offset));
    triangle.close();
    if let Ok(built) = triangle.build() {
        window.paint_path(built, color);
    }
}

impl RenderOnce for UsageRing {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let fraction = self.fraction;
        let percent = (fraction * 100.0).round() as u32;
        let tone = Self::tone_for_fraction(fraction);
        let shows_triangle = Self::shows_warning_triangle(fraction);
        let arc_color = Self::arc_color(tone, cx);
        let track_color = if self.size.is_compact() {
            cx.theme().colors().text_muted.opacity(0.30)
        } else {
            cx.theme().colors().element_hover
        };
        let diameter = self.size.diameter();
        let stroke_width = self.size.stroke_width();
        let show_inline_percent = self
            .show_percentage
            .unwrap_or_else(|| Self::shows_inline_percentage(self.size, fraction));
        let show_center_percent = self.size == UsageRingSize::Lg32 && !shows_triangle;
        let text_color = match tone {
            UsageRingTone::Normal => cx.theme().colors().text_muted,
            UsageRingTone::Warning => cx.theme().status().warning,
            UsageRingTone::Danger => cx.theme().status().error,
        };
        let percent_label: SharedString = format!("{percent}%").into();
        let aria_label = self
            .aria_label
            .unwrap_or_else(|| format!("{percent} percent of context used").into());

        let ring_element = div()
            .relative()
            .flex_none()
            .size(diameter)
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _cx| {
                        let center = bounds.center();
                        let radius = (bounds.size.width.min(bounds.size.height) * 0.5
                            - stroke_width * 0.5
                            - px(0.5))
                        .max(px(1.5));

                        paint_ring_arc(window, center, radius, stroke_width, 1.0, track_color, false);
                        paint_ring_arc(
                            window,
                            center,
                            radius,
                            stroke_width,
                            fraction,
                            arc_color,
                            true,
                        );

                        if shows_triangle {
                            paint_warning_triangle(window, center, arc_color);
                        }
                    },
                )
                .size_full(),
            )
            .when(show_center_percent, |this| {
                this.child(
                    h_flex()
                        .absolute()
                        .inset_0()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(text_color)
                                .child(percent_label.clone()),
                        ),
                )
            });

        let is_interactive = self.on_click.is_some() || self.tooltip.is_some();
        let container_id = self
            .id
            .unwrap_or_else(|| ElementId::Name(format!("usage-ring-{percent}").into()));

        h_flex()
            .id(container_id)
            .role(Role::ProgressIndicator)
            .aria_label(aria_label)
            .flex_none()
            .items_center()
            .justify_center()
            .gap_1()
            .when(is_interactive, |this| {
                this.min_w(px(24.0)).min_h(px(24.0)).px(px(2.0))
            })
            .when_some(self.on_click, |this, on_click| {
                this.cursor_pointer().on_click(move |event, window, cx| {
                    (on_click)(event, window, cx);
                })
            })
            .when_some(self.tooltip, |this, tooltip| {
                this.tooltip(move |window, cx| tooltip(window, cx))
            })
            .child(ring_element)
            .when(show_inline_percent, |this| {
                this.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(text_color)
                        .child(percent_label),
                )
            })
    }
}

impl Component for UsageRing {
    fn scope() -> ComponentScope {
        ComponentScope::Status
    }

    fn description() -> &'static str {
        UsageRing::DOCS
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        example_group(vec![
            single_example(
                "Compact 16px Thresholds",
                h_flex()
                    .gap_4()
                    .items_center()
                    .child(UsageRing::new(0.32).id("preview_32"))
                    .child(UsageRing::new(0.62).id("preview_62"))
                    .child(UsageRing::new(0.82).id("preview_82"))
                    .child(UsageRing::new(0.94).id("preview_94"))
                    .into_any_element(),
            ),
            single_example(
                "Large 32px Thresholds",
                h_flex()
                    .gap_4()
                    .items_center()
                    .child(
                        UsageRing::new(0.45)
                            .id("preview_lg_45")
                            .size(UsageRingSize::Lg32),
                    )
                    .child(
                        UsageRing::new(0.80)
                            .id("preview_lg_80")
                            .size(UsageRingSize::Lg32),
                    )
                    .child(
                        UsageRing::new(0.95)
                            .id("preview_lg_95")
                            .size(UsageRingSize::Lg32),
                    )
                    .into_any_element(),
            ),
        ])
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_ring_thresholds_and_br23_warning_triangle() {
        assert_eq!(UsageRing::tone_for_fraction(0.0), UsageRingTone::Normal);
        assert_eq!(UsageRing::tone_for_fraction(0.74), UsageRingTone::Normal);
        assert_eq!(UsageRing::tone_for_fraction(0.75), UsageRingTone::Warning);
        assert_eq!(UsageRing::tone_for_fraction(0.89), UsageRingTone::Warning);
        assert_eq!(UsageRing::tone_for_fraction(0.90), UsageRingTone::Danger);
        assert_eq!(UsageRing::tone_for_fraction(1.0), UsageRingTone::Danger);

        assert!(!UsageRing::shows_warning_triangle(0.74));
        assert!(UsageRing::shows_warning_triangle(0.75));
        assert!(UsageRing::shows_warning_triangle(0.89));
        assert!(!UsageRing::shows_warning_triangle(0.90));
    }

    #[test]
    fn compact_ring_hides_percent_below_fifty_and_shows_from_fifty() {
        assert!(!UsageRing::shows_inline_percentage(
            UsageRingSize::Compact16,
            0.49
        ));
        assert!(UsageRing::shows_inline_percentage(
            UsageRingSize::Compact16,
            0.50
        ));
        assert!(UsageRing::shows_inline_percentage(
            UsageRingSize::Sm14,
            0.78
        ));
        assert!(!UsageRing::shows_inline_percentage(
            UsageRingSize::Lg32,
            0.80
        ));
    }

    #[gpui::test]
    fn usage_ring_normal_arc_is_neutral_not_selene_or_harvest(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            theme_settings::load_user_theme(
                &theme::ThemeRegistry::global(cx),
                include_bytes!("../../../../../assets/themes/moon/moon.json"),
            )
            .expect("bundled moon themes load");
        });

        for theme_name in [
            theme::MOON_NOCTURNE_THEME,
            theme::MOON_DAYMOON_THEME,
            theme::MOON_ECLIPSE_THEME,
        ] {
            cx.update(|cx| {
                let selected = theme::ThemeRegistry::global(cx)
                    .get(theme_name)
                    .expect("moon theme exists");
                theme::GlobalTheme::update_theme(cx, selected);

                let normal = UsageRing::arc_color(UsageRingTone::Normal, cx);
                assert_eq!(normal, cx.theme().colors().text_muted);
                assert_ne!(normal, cx.theme().moon().accent_human);
                assert_ne!(normal, cx.theme().moon().accent_agent);
                assert_eq!(
                    UsageRing::arc_color(UsageRingTone::Warning, cx),
                    cx.theme().status().warning
                );
                assert_eq!(
                    UsageRing::arc_color(UsageRingTone::Danger, cx),
                    cx.theme().status().error
                );
            });
        }
    }
}
