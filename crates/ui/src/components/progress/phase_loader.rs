use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::PI;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use documented::Documented;
use gpui::{Hsla, PathBuilder, Role, WindowId, canvas, point};

use crate::{LoopBudget, LoopKind, LoopLease, lerp_hsla, prelude::*};

/// Total duration of one full indeterminate 16-phase cycle (150ms × 16 = 2.4s).
pub const PHASE_LOADER_CYCLE: Duration = Duration::from_millis(2400);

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
    /// Swells waxing crescent -> first quarter -> waxing gibbous and back on a cosine curve, so the
    /// terminator glides with no jump between frames or cycles. Intentionally skips Full (Full means
    /// complete); reaching waning phases would need Full or New to flip the lit limb without a jump.
    pub fn for_indeterminate(cycle_fraction: f32) -> Self {
        let span = INDETERMINATE_MAX_LIT - INDETERMINATE_MIN_LIT;
        Self {
            waxing: true,
            lit_fraction: INDETERMINATE_MIN_LIT + span * indeterminate_swell(cycle_fraction),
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

    /// The illuminated color while looping. Agent light warms from gold at the crescent to
    /// moonlight white at the gibbous and back, in step with the phase; other variants hold
    /// their [`Self::lit_color`].
    pub fn indeterminate_lit_color(self, size: Pixels, cycle_fraction: f32, cx: &App) -> Hsla {
        match self {
            Self::Agent => lerp_hsla(
                cx.theme().moon().accent_agent,
                cx.theme().moon().terminator_light,
                indeterminate_swell(cycle_fraction),
            ),
            _ => self.lit_color(size, cx),
        }
    }
}

/// `0.0` at the thin crescent, `1.0` at the gibbous, easing on a cosine so nothing jumps.
fn indeterminate_swell(cycle_fraction: f32) -> f32 {
    0.5 - 0.5 * (2.0 * PI * cycle_fraction.rem_euclid(1.0)).cos()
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

/// One clock and one [`LoopLease`] per window, shared by every looping [`PhaseLoader`] in it, so
/// they wax and wane in step and take a single slot of the [`LoopBudget`] however many are shown.
struct PhaseLoaderClock {
    started_at: Instant,
    lease: RefCell<Option<LoopLease>>,
}

thread_local! {
    static CLOCKS: RefCell<HashMap<WindowId, Weak<PhaseLoaderClock>>> =
        RefCell::new(HashMap::new());
}

impl PhaseLoaderClock {
    /// The window's clock, started fresh once the last loader holding it is gone.
    fn for_window(window: &Window) -> Rc<Self> {
        let window_id = window.window_handle().window_id();
        CLOCKS.with_borrow_mut(|clocks| {
            clocks.retain(|_, clock| clock.strong_count() > 0);
            if let Some(clock) = clocks.get(&window_id).and_then(Weak::upgrade) {
                return clock;
            }
            let clock = Rc::new(Self {
                started_at: Instant::now(),
                lease: RefCell::new(None),
            });
            clocks.insert(window_id, Rc::downgrade(&clock));
            clock
        })
    }
}

struct PhaseLoaderLoopState {
    clock: Rc<PhaseLoaderClock>,
}

/// Lunar phase progress indicator replacing generic spinning loaders.
///
/// Indeterminate loops share one [`LoopLease`] per window from [`LoopBudget`], enforcing at most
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
        let error_color = theme.status().error;

        // Cycle position while looping; `None` holds the static first quarter.
        let cycle_fraction = match self.mode {
            PhaseLoaderMode::Indeterminate => {
                if let Some(override_fraction) = self.phase_override {
                    Some(override_fraction)
                } else if cx.reduce_motion() {
                    None
                } else {
                    let loop_kind = self.loop_kind;
                    let clock = window
                        .use_keyed_state((self.id.clone(), "phase_loader_loop"), cx, |window, _| {
                            PhaseLoaderLoopState {
                                clock: PhaseLoaderClock::for_window(window),
                            }
                        })
                        .read(cx)
                        .clock
                        .clone();
                    let mut lease = clock.lease.borrow_mut();
                    if lease.as_ref().is_none_or(|lease| !lease.is_active()) {
                        *lease = LoopBudget::acquire(window, cx, loop_kind);
                    }
                    lease.as_ref().map(|lease| {
                        lease.request_frame_if_due(window);
                        clock.started_at.elapsed().as_secs_f32() / PHASE_LOADER_CYCLE.as_secs_f32()
                    })
                }
            }
            _ => None,
        };
        let lit_color = match cycle_fraction {
            Some(fraction) => self
                .variant
                .indeterminate_lit_color(self.size, fraction, cx),
            None => self.variant.lit_color(self.size, cx),
        };

        let geometry = match self.mode {
            PhaseLoaderMode::Indeterminate => cycle_fraction.map_or(
                PhaseGeometry::FIRST_QUARTER,
                PhaseGeometry::for_indeterminate,
            ),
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
    use crate::MoonDuration;
    use gpui::{Entity, Rgba};

    #[test]
    fn indeterminate_cycle_skips_full_and_stays_visible() {
        assert_eq!(PHASE_LOADER_CYCLE, MoonDuration::PHASE_STEP * 16);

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
        assert!(PhaseGeometry::for_indeterminate(0.6).waxing);
    }

    #[test]
    fn indeterminate_cycle_moves_without_jumps() {
        // 30fps over the 2.4s cycle, plus one step past the wrap.
        let steps = 72;
        let mut previous = PhaseGeometry::for_indeterminate(0.0);
        for step in 1..=steps + 1 {
            let geometry = PhaseGeometry::for_indeterminate(step as f32 / steps as f32);
            assert_eq!(
                geometry.waxing, previous.waxing,
                "lit limb flipped at step {step}"
            );
            assert!(
                (geometry.lit_fraction - previous.lit_fraction).abs() < 0.04,
                "terminator jumped at step {step}: {} -> {}",
                previous.lit_fraction,
                geometry.lit_fraction
            );
            previous = geometry;
        }

        assert!(
            (PhaseGeometry::for_indeterminate(0.0).lit_fraction - INDETERMINATE_MIN_LIT).abs()
                < 1e-5
        );
        assert!(
            (PhaseGeometry::for_indeterminate(0.5).lit_fraction - INDETERMINATE_MAX_LIT).abs()
                < 1e-5
        );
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
    fn indeterminate_loop_keeps_ticking_when_a_render_lands_before_the_30fps_slot(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });

        struct Loading;
        impl gpui::Render for Loading {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                PhaseLoader::new("loading")
            }
        }

        let (_view, cx) = cx.add_window_view(|_, _| Loading);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(
                window.simulate_next_frame(cx) > 0,
                "the first frame is requested"
            );
            assert_eq!(LoopBudget::frames_requested(window), 1);

            // A redraw well inside 33ms must still leave a tick waiting, or the loop stalls.
            window.draw(cx).clear(cx);
            assert!(
                window.simulate_next_frame(cx) > 0,
                "a throttled render keeps a tick queued"
            );
            assert_eq!(LoopBudget::frames_requested(window), 1);
        });

        std::thread::sleep(Duration::from_millis(40));
        cx.update(|window, cx| {
            assert!(window.simulate_next_frame(cx) > 0);
            assert_eq!(
                LoopBudget::frames_requested(window),
                2,
                "the waiting tick redraws once due"
            );
        });
    }

    #[gpui::test]
    fn every_loader_in_a_window_shares_one_lease_and_keeps_its_view_moving(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::cell::Cell;

        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });

        struct Loaders {
            prefix: &'static str,
            renders: Rc<Cell<usize>>,
        }
        impl gpui::Render for Loaders {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                h_flex()
                    .child(PhaseLoader::new((self.prefix, 0usize)))
                    .child(
                        PhaseLoader::new((self.prefix, 1usize)).variant(PhaseLoaderVariant::Agent),
                    )
            }
        }
        struct Root {
            title_bar: Entity<Loaders>,
            chat: Entity<Loaders>,
        }
        impl gpui::Render for Root {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                v_flex()
                    .child(self.title_bar.clone())
                    .child(self.chat.clone())
            }
        }

        let title_bar_renders = Rc::new(Cell::new(0));
        let chat_renders = Rc::new(Cell::new(0));
        let (_root, cx) = cx.add_window_view({
            let title_bar_renders = title_bar_renders.clone();
            let chat_renders = chat_renders.clone();
            move |_, cx| Root {
                title_bar: cx.new(|_| Loaders {
                    prefix: "title",
                    renders: title_bar_renders,
                }),
                chat: cx.new(|_| Loaders {
                    prefix: "chat",
                    renders: chat_renders,
                }),
            }
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                LoopBudget::active_loops(window),
                1,
                "four loaders across two views take one loop slot"
            );
        });
        let (title_before, chat_before) = (title_bar_renders.get(), chat_renders.get());

        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(40));
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
        assert!(
            title_bar_renders.get() >= title_before + 3,
            "the title bar loaders keep moving"
        );
        assert!(
            chat_renders.get() >= chat_before + 3,
            "the chat loaders keep moving"
        );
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

                let agent = PhaseLoaderVariant::Agent;
                let gold = agent.indeterminate_lit_color(px(14.0), 0.0, cx);
                let moonlight = agent.indeterminate_lit_color(px(14.0), 0.5, cx);
                let between = agent.indeterminate_lit_color(px(14.0), 0.25, cx);
                assert_eq!(
                    Rgba::from(gold),
                    Rgba::from(cx.theme().moon().accent_agent),
                    "the thin agent crescent is gold in {theme_name}"
                );
                assert_eq!(
                    Rgba::from(moonlight),
                    Rgba::from(cx.theme().moon().terminator_light),
                    "the agent gibbous is moonlight in {theme_name}"
                );
                assert_ne!(between, gold);
                assert_ne!(between, moonlight);
                assert_eq!(
                    PhaseLoaderVariant::Human.indeterminate_lit_color(px(14.0), 0.5, cx),
                    human_color,
                    "human light holds its color in {theme_name}"
                );
            });
        }
    }
}
