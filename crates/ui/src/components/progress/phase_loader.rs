use std::f32::consts::PI;
use std::time::{Duration, Instant};

use documented::Documented;
use gpui::{Hsla, PathBuilder, Role, canvas, point};

use crate::{LoopBudget, LoopKind, LoopLease, MoonDuration, prelude::*};

/// Total duration of one full indeterminate 8-phase cycle (150ms × 8 = 1.2s).
pub const PHASE_LOADER_CYCLE: Duration = Duration::from_millis(1200);

const INDETERMINATE_MIN_LIT: f32 = 0.12;
const INDETERMINATE_MAX_LIT: f32 = 0.84;
const DETERMINATE_MIN_LIT: f32 = 0.10;
const ARC_SEGMENTS: usize = 32;

/// Continuous lunar phase geometry used to paint [`PhaseLoader`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhaseGeometry {
    /// Whether the right limb is illuminated (waxing) or the left limb is illuminated (waning).
    pub waxing: bool,
    /// Fraction of the disc diameter illuminated, in `0.0..=1.0`.
    pub lit_fraction: f32,
}

impl PhaseGeometry {
    /// Static first-quarter fallback used when Reduce Motion is active or loop budget is full.
    pub const FIRST_QUARTER: Self = Self {
        waxing: true,
        lit_fraction: 0.5,
    };

    /// Fully illuminated moon representing completion.
    pub const FULL: Self = Self {
        waxing: true,
        lit_fraction: 1.0,
    };

    /// Computes continuous indeterminate lunar geometry for a normalized cycle position `[0.0, 1.0)`.
    ///
    /// Sweeps waxing crescent -> first quarter -> waxing gibbous -> waning gibbous -> last quarter
    /// -> waning crescent while intentionally skipping Full (Full means complete).
    pub fn for_indeterminate(cycle_fraction: f32) -> Self {
        let normalized = cycle_fraction.rem_euclid(1.0);
        let span = INDETERMINATE_MAX_LIT - INDETERMINATE_MIN_LIT;
        if normalized < 0.5 {
            let phase = normalized * 2.0;
            Self {
                waxing: true,
                lit_fraction: INDETERMINATE_MIN_LIT + span * phase,
            }
        } else {
            let phase = (normalized - 0.5) * 2.0;
            Self {
                waxing: false,
                lit_fraction: INDETERMINATE_MAX_LIT - span * phase,
            }
        }
    }

    /// Maps determinate progress `0.0..=1.0` from a visible thin crescent (`>= 10%`) to Full (`100%`).
    pub fn for_determinate(progress: f32) -> Self {
        let clamped = progress.clamp(0.0, 1.0);
        Self {
            waxing: true,
            lit_fraction: DETERMINATE_MIN_LIT + (1.0 - DETERMINATE_MIN_LIT) * clamped,
        }
    }
}

/// Light-source variant for [`PhaseLoader`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PhaseLoaderVariant {
    /// Human or system work (indexing, LSP, file search) — Selene light source.
    #[default]
    Human,
    /// Agent work (thinking, running tools) — Harvest light source.
    Agent,
    /// Neutral foreground for tinted/solid surfaces (e.g. loading buttons).
    Neutral,
    /// Explicit foreground color override.
    Custom(Hsla),
}

impl PhaseLoaderVariant {
    /// Resolves the illuminated phase color for the active theme and loader diameter.
    pub fn lit_color(self, size: Pixels, cx: &App) -> Hsla {
        match self {
            Self::Human => {
                if size >= px(24.0) {
                    cx.theme().moon().terminator_light
                } else {
                    cx.theme().moon().accent_human
                }
            }
            Self::Agent => cx.theme().moon().accent_agent,
            Self::Neutral => cx.theme().colors().text_muted,
            Self::Custom(color) => color,
        }
    }
}

/// Operating mode of [`PhaseLoader`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PhaseLoaderMode {
    /// Continuous waxing/waning loop (never reaches Full).
    #[default]
    Indeterminate,
    /// Progress `0.0..=1.0` mapped from thin crescent (`>= 10%`) to Full (`100%`).
    Determinate(f32),
    /// Fully illuminated moon.
    Complete,
    /// Paused at a determinate progress fraction with 60% opacity.
    Paused(f32),
    /// Error disc with centered cross.
    Error,
}

struct PhaseLoaderLoopState {
    started_at: Instant,
    lease: Option<LoopLease>,
}

/// Lunar phase progress indicator replacing generic spinning loaders.
///
/// Indeterminate loops always acquire a [`LoopLease`] from [`LoopBudget`], enforcing at most
/// 2 concurrent loops at 30fps and halting immediately on window blur or Reduce Motion.
#[derive(IntoElement, Documented, RegisterComponent)]
pub struct PhaseLoader {
    id: ElementId,
    size: Pixels,
    variant: PhaseLoaderVariant,
    mode: PhaseLoaderMode,
    loop_kind: LoopKind,
    phase_override: Option<f32>,
    aria_label: Option<SharedString>,
}

impl PhaseLoader {
    /// Creates an indeterminate `14px` [`PhaseLoader`] using the human light source.
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            size: px(14.0),
            variant: PhaseLoaderVariant::Human,
            mode: PhaseLoaderMode::Indeterminate,
            loop_kind: LoopKind::PhaseLoader,
            phase_override: None,
            aria_label: None,
        }
    }

    /// Creates a determinate [`PhaseLoader`] for progress in `0.0..=1.0`.
    pub fn determinate(id: impl Into<ElementId>, progress: f32) -> Self {
        Self::new(id).mode(PhaseLoaderMode::Determinate(progress))
    }

    /// Sets the loader diameter in pixels (canonical sizes: 10, 12, 14, 16, 24, 48, 96).
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    /// Sets the light-source color variant.
    pub fn variant(mut self, variant: PhaseLoaderVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Sets the operating mode.
    pub fn mode(mut self, mode: PhaseLoaderMode) -> Self {
        self.mode = mode;
        self
    }

    /// Sets the [`LoopKind`] priority used when acquiring from [`LoopBudget`].
    pub fn loop_kind(mut self, loop_kind: LoopKind) -> Self {
        self.loop_kind = loop_kind;
        self
    }

    /// Fixes the indeterminate cycle position `[0.0, 1.0)` for deterministic rendering/tests.
    pub fn phase_override(mut self, cycle_fraction: f32) -> Self {
        self.phase_override = Some(cycle_fraction);
        self
    }

    /// Sets the accessible label announced for this progress indicator.
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }
}

fn build_disc_path(center: gpui::Point<Pixels>, radius: Pixels) -> Option<gpui::Path<Pixels>> {
    let mut builder = PathBuilder::fill();
    for step in 0..=ARC_SEGMENTS * 2 {
        let angle = (step as f32 / (ARC_SEGMENTS * 2) as f32) * 2.0 * PI;
        let vertex = point(
            center.x + radius * angle.cos(),
            center.y + radius * angle.sin(),
        );
        if step == 0 {
            builder.move_to(vertex);
        } else {
            builder.line_to(vertex);
        }
    }
    builder.close();
    builder.build().ok()
}

fn build_lit_phase_path(
    center: gpui::Point<Pixels>,
    radius: Pixels,
    geometry: PhaseGeometry,
) -> Option<gpui::Path<Pixels>> {
    let lit = geometry.lit_fraction.clamp(0.0, 1.0);
    if lit <= 0.001 {
        return None;
    }
    if lit >= 0.999 {
        return build_disc_path(center, radius);
    }

    let side_sign = if geometry.waxing { 1.0_f32 } else { -1.0_f32 };
    // Horizontal semi-axis of the terminator ellipse relative to the lit limb.
    let terminator_x = (1.0 - 2.0 * lit) * side_sign;
    let mut builder = PathBuilder::fill();

    // Outer illuminated limb semicircle from top (phi = 0) to bottom (phi = PI).
    for step in 0..=ARC_SEGMENTS {
        let phi = (step as f32 / ARC_SEGMENTS as f32) * PI;
        let vertex = point(
            center.x + radius * (side_sign * phi.sin()),
            center.y - radius * phi.cos(),
        );
        if step == 0 {
            builder.move_to(vertex);
        } else {
            builder.line_to(vertex);
        }
    }

    // Elliptical terminator returning from bottom (phi = PI) to top (phi = 0).
    for step in (0..=ARC_SEGMENTS).rev() {
        let phi = (step as f32 / ARC_SEGMENTS as f32) * PI;
        let vertex = point(
            center.x + radius * (terminator_x * phi.sin()),
            center.y - radius * phi.cos(),
        );
        builder.line_to(vertex);
    }

    builder.close();
    builder.build().ok()
}

impl RenderOnce for PhaseLoader {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let high_contrast = theme.moon_tokens().high_contrast;
        let is_paused = matches!(self.mode, PhaseLoaderMode::Paused(_));
        let is_error = matches!(self.mode, PhaseLoaderMode::Error);
        let shadow_color = if is_error {
            theme.status().error.opacity(0.30)
        } else {
            theme.colors().text_muted.opacity(0.18)
        };
        let lit_color = self.variant.lit_color(self.size, cx);
        let error_color = theme.status().error;

        let geometry = match self.mode {
            PhaseLoaderMode::Indeterminate => {
                if let Some(override_fraction) = self.phase_override {
                    PhaseGeometry::for_indeterminate(override_fraction)
                } else if cx.reduce_motion() {
                    PhaseGeometry::FIRST_QUARTER
                } else {
                    let loop_kind = self.loop_kind;
                    let state = window.use_keyed_state(
                        (self.id.clone(), "phase_loader_loop"),
                        cx,
                        |window, cx| PhaseLoaderLoopState {
                            started_at: Instant::now(),
                            lease: LoopBudget::acquire(window, cx, loop_kind),
                        },
                    );
                    state.update(cx, |state, cx| {
                        if state.lease.is_none() {
                            state.lease = LoopBudget::acquire(window, cx, loop_kind);
                        }
                        if let Some(lease) = &state.lease {
                            lease.request_frame_if_due(window);
                            let cycle_ms = (MoonDuration::PHASE_STEP.as_secs_f32() * 8.0).max(0.1);
                            let elapsed = state.started_at.elapsed().as_secs_f32() / cycle_ms;
                            PhaseGeometry::for_indeterminate(elapsed)
                        } else {
                            PhaseGeometry::FIRST_QUARTER
                        }
                    })
                }
            }
            PhaseLoaderMode::Determinate(progress) | PhaseLoaderMode::Paused(progress) => {
                PhaseGeometry::for_determinate(progress)
            }
            PhaseLoaderMode::Complete => PhaseGeometry::FULL,
            PhaseLoaderMode::Error => PhaseGeometry {
                waxing: true,
                lit_fraction: 0.0,
            },
        };

        let size = self.size;
        let aria_label = self
            .aria_label
            .unwrap_or_else(|| match self.mode {
                PhaseLoaderMode::Determinate(progress) => {
                    format!("Loading, {} percent", (progress.clamp(0.0, 1.0) * 100.0).round() as u32)
                        .into()
                }
                PhaseLoaderMode::Complete => "Complete".into(),
                PhaseLoaderMode::Paused(_) => "Paused".into(),
                PhaseLoaderMode::Error => "Failed".into(),
                PhaseLoaderMode::Indeterminate => "Loading".into(),
            });

        div()
            .id(self.id)
            .role(Role::ProgressIndicator)
            .aria_label(aria_label)
            .flex_none()
            .size(size)
            .when(is_paused, |this| this.opacity(0.6))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _cx| {
                        let center = bounds.center();
                        let radius = (bounds.size.width.min(bounds.size.height) * 0.5 - px(0.5))
                            .max(px(1.0));

                        if let Some(shadow_disc) = build_disc_path(center, radius) {
                            window.paint_path(shadow_disc, shadow_color);
                        }

                        if is_error {
                            let half_cross = (radius * 0.45).max(px(2.5));
                            let stroke = (size * 0.1).max(px(1.2));
                            let mut cross_one = PathBuilder::stroke(stroke);
                            cross_one.move_to(point(center.x - half_cross, center.y - half_cross));
                            cross_one.line_to(point(center.x + half_cross, center.y + half_cross));
                            if let Ok(path) = cross_one.build() {
                                window.paint_path(path, error_color);
                            }

                            let mut cross_two = PathBuilder::stroke(stroke);
                            cross_two.move_to(point(center.x + half_cross, center.y - half_cross));
                            cross_two.line_to(point(center.x - half_cross, center.y + half_cross));
                            if let Ok(path) = cross_two.build() {
                                window.paint_path(path, error_color);
                            }
                            return;
                        }

                        if let Some(lit_path) = build_lit_phase_path(center, radius, geometry) {
                            window.paint_path(lit_path, lit_color);
                        }

                        if size >= px(24.0) && !high_contrast {
                            let mut rim = PathBuilder::stroke(px(1.0));
                            for step in 0..=ARC_SEGMENTS * 2 {
                                let angle = (step as f32 / (ARC_SEGMENTS * 2) as f32) * 2.0 * PI;
                                let vertex = point(
                                    center.x + radius * angle.cos(),
                                    center.y + radius * angle.sin(),
                                );
                                if step == 0 {
                                    rim.move_to(vertex);
                                } else {
                                    rim.line_to(vertex);
                                }
                            }
                            rim.close();
                            if let Ok(path) = rim.build() {
                                window.paint_path(path, lit_color.opacity(0.30));
                            }
                        }
                    },
                )
                .size_full(),
            )
    }
}

impl Component for PhaseLoader {
    fn scope() -> ComponentScope {
        ComponentScope::Status
    }

    fn description() -> &'static str {
        PhaseLoader::DOCS
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        example_group(vec![
            single_example(
                "Indeterminate (Human & Agent)",
                h_flex()
                    .gap_4()
                    .items_center()
                    .child(PhaseLoader::new("preview_human").size(px(16.0)))
                    .child(
                        PhaseLoader::new("preview_agent")
                            .variant(PhaseLoaderVariant::Agent)
                            .size(px(16.0)),
                    )
                    .child(
                        PhaseLoader::new("preview_large")
                            .variant(PhaseLoaderVariant::Human)
                            .size(px(24.0)),
                    )
                    .into_any_element(),
            ),
            single_example(
                "Determinate Phases",
                h_flex()
                    .gap_4()
                    .items_center()
                    .child(PhaseLoader::determinate("preview_0", 0.0).size(px(20.0)))
                    .child(PhaseLoader::determinate("preview_50", 0.5).size(px(20.0)))
                    .child(PhaseLoader::determinate("preview_100", 1.0).size(px(20.0)))
                    .child(
                        PhaseLoader::new("preview_err")
                            .mode(PhaseLoaderMode::Error)
                            .size(px(20.0)),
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
    fn indeterminate_cycle_skips_full_and_stays_visible() {
        assert_eq!(PHASE_LOADER_CYCLE, MoonDuration::PHASE_STEP * 8);

        for step in 0..100 {
            let fraction = step as f32 / 100.0;
            let geometry = PhaseGeometry::for_indeterminate(fraction);
            assert!(
                geometry.lit_fraction >= 0.10,
                "indeterminate phase at {fraction} must remain visible (lit={})",
                geometry.lit_fraction
            );
            assert!(
                geometry.lit_fraction < 0.95,
                "indeterminate phase at {fraction} must never reach Full (lit={})",
                geometry.lit_fraction
            );
        }

        assert!(PhaseGeometry::for_indeterminate(0.1).waxing);
        assert!(!PhaseGeometry::for_indeterminate(0.6).waxing);
    }

    #[test]
    fn determinate_maps_zero_to_visible_crescent_and_one_to_full() {
        let start = PhaseGeometry::for_determinate(0.0);
        assert!(start.waxing);
        assert!((start.lit_fraction - 0.10).abs() < 1e-5);

        let mid = PhaseGeometry::for_determinate(0.5);
        assert!(mid.lit_fraction > 0.5 && mid.lit_fraction < 0.6);

        let done = PhaseGeometry::for_determinate(1.0);
        assert!((done.lit_fraction - 1.0).abs() < 1e-5);
    }

    #[gpui::test]
    fn phase_loader_renders_across_all_three_moon_themes(cx: &mut gpui::TestAppContext) {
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

                let human_color = PhaseLoaderVariant::Human.lit_color(px(14.0), cx);
                let agent_color = PhaseLoaderVariant::Agent.lit_color(px(14.0), cx);
                assert_ne!(
                    human_color, agent_color,
                    "human and agent phase loader colors must stay distinct in {theme_name}"
                );
                assert_eq!(human_color, cx.theme().moon().accent_human);
                assert_eq!(agent_color, cx.theme().moon().accent_agent);
            });
        }
    }
}
