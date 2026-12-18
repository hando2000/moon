use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    App, Context, Global, ObjectFit, Render, SharedString, Window, WindowBounds,
    WindowDecorations, WindowHandle, WindowKind, WindowOptions, div, img, point, px, size,
};
use theme::{ActiveTheme as _, GlobalTheme, MOON_DAYMOON_THEME};
use ui::{LoopBudget, LoopKind, LoopLease, MoonEasing};

/// Mark disc size from Splash preview (Starlit Crescent at ~136).
const MARK_SIZE: f32 = 136.0;
/// Horizontal inset so a 136 mark centers in the 560 splash card (preview left: 212).
const MARK_LEFT: f32 = 212.0;
const MARK_TOP: f32 = 72.0;
const WORDMARK_TOP: f32 = 250.0;
const WORDMARK_WIDTH: f32 = 148.0;
const WORDMARK_HEIGHT: f32 = 36.0;
const TAGLINE_TOP: f32 = 296.0;

/// Splash appears only once startup has already taken this long (NFR-02, CR-21).
pub const SHOW_AFTER: Duration = Duration::from_millis(600);
/// The splash window closes by this long after the workspace is usable.
pub const DISMISS_GRACE: Duration = Duration::from_millis(240);
/// Reduce Motion uses the shorter crossfade from 07 §5.
pub const REDUCED_DISMISS: Duration = Duration::from_millis(120);
/// Phase text replaces the brand timeline once startup passes 1.2s (UC-01 E1).
pub const PHASE_AFTER: Duration = Duration::from_millis(1_200);
/// Moonrise travel. A ready app before this point keeps the final frame.
pub const MOONRISE: Duration = Duration::from_millis(480);
/// Ceiling for the splash decision microbench. NFR-01 compares `startup.workspace_usable`
/// across two default-mode runs, with the splash path and without it.
pub const MAX_STARTUP_OVERHEAD: Duration = Duration::from_millis(50);

const SPLASH_WIDTH: f32 = 560.0;
const SPLASH_HEIGHT: f32 = 360.0;
const STARFIELD: [(f32, f32, f32); 7] = [
    (48.0, 36.0, 2.0),
    (120.0, 78.0, 1.0),
    (186.0, 42.0, 2.0),
    (410.0, 28.0, 1.0),
    (468.0, 64.0, 2.0),
    (512.0, 40.0, 1.0),
    (250.0, 22.0, 1.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    /// Usable before [`SHOW_AFTER`], or the clock has not reached it yet.
    Hidden,
    /// Warm start, or Reduce Motion: static moon, no Moonrise.
    Abbreviated,
    /// First launch that is still starting after 600ms.
    Moonrise,
}

#[derive(Clone, Copy, Debug)]
pub struct DecideInput {
    pub now: Duration,
    pub usable_at: Option<Duration>,
    pub first_launch: bool,
    pub reduce_motion: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decision {
    pub presentation: Presentation,
    pub show_at: Option<Duration>,
    pub dismiss_at: Option<Duration>,
    pub phase_label: bool,
    /// Splash never sits on the path that records workspace usable.
    pub blocks_workspace: bool,
}

pub fn dismiss_grace(reduce_motion: bool) -> Duration {
    if reduce_motion {
        REDUCED_DISMISS
    } else {
        DISMISS_GRACE
    }
}

pub fn shows_stars(daymoon: bool) -> bool {
    !daymoon
}

/// Pure splash schedule. `usable_at <= 600ms` never shows a window, so a warm
/// start cannot replay Moonrise (BR-06). A shown window's `dismiss_at` is at
/// most `usable_at + 240ms`.
pub fn decide(input: DecideInput) -> Decision {
    let DecideInput {
        now,
        usable_at,
        first_launch,
        reduce_motion,
    } = input;
    let grace = dismiss_grace(reduce_motion);

    if let Some(usable_at) = usable_at
        && usable_at <= SHOW_AFTER
    {
        return Decision {
            presentation: Presentation::Hidden,
            show_at: None,
            dismiss_at: None,
            phase_label: false,
            blocks_workspace: false,
        };
    }

    if now < SHOW_AFTER && usable_at.is_none() {
        return Decision {
            presentation: Presentation::Hidden,
            show_at: Some(SHOW_AFTER),
            dismiss_at: None,
            phase_label: false,
            blocks_workspace: false,
        };
    }

    let presentation = if first_launch && !reduce_motion {
        Presentation::Moonrise
    } else {
        Presentation::Abbreviated
    };
    let dismiss_at = usable_at.map(|usable_at| usable_at.saturating_add(grace));
    let phase_label = match usable_at {
        Some(usable_at) => {
            now >= PHASE_AFTER && usable_at > PHASE_AFTER && now < usable_at.saturating_add(grace)
        }
        None => now >= PHASE_AFTER,
    };

    Decision {
        presentation,
        show_at: Some(SHOW_AFTER),
        dismiss_at,
        phase_label,
        blocks_workspace: false,
    }
}

/// A focused frame is usable when the root file tree is drawn, or when there is no
/// worktree yet (welcome / empty project) so the splash cannot hang.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsableFrame {
    pub focused: bool,
    /// `None` means the window has no visible worktree.
    pub roots_ready: Option<bool>,
}

pub fn frame_is_usable(frame: UsableFrame) -> bool {
    match frame.roots_ready {
        // No visible worktree (Home / Welcome): do not require focus. Empty Home
        // often never focuses a handle, and waiting forever leaves Moonrise stuck
        // on "Waking the editor…".
        None => true,
        Some(roots_ready) => frame.focused && roots_ready,
    }
}

pub fn first_launch_from_kind(kind: moon_metrics::StartupLaunchKind) -> bool {
    matches!(kind, moon_metrics::StartupLaunchKind::First)
}

pub fn moonrise_offset(since_show: Duration, presentation: Presentation) -> f32 {
    if presentation != Presentation::Moonrise {
        return 0.0;
    }
    let progress = (since_show.as_secs_f32() / MOONRISE.as_secs_f32()).clamp(0.0, 1.0);
    let eased = MoonEasing::MoonEase.curve()(progress);
    40.0 * (1.0 - eased)
}

/// Records `Mark::AppLaunched` at the process instant, before the metrics directory exists.
pub fn record_process_launch(launched_at: Instant) {
    moon_metrics::mark_at(moon_metrics::Mark::AppLaunched, launched_at);
}

/// Arms the splash clock from the process launch instant. The window is not opened here.
/// A broken history file is a warm start: Moonrise only plays on a real first launch.
pub fn arm(launched_at: Instant, cx: &mut App) {
    let first_launch = first_launch_from_kind(moon_metrics::startup_launch_kind());
    begin(launched_at, first_launch, cx);
}

/// Same clock as [`arm`] without reading metrics. Tests use this so they do not touch `data_dir`.
pub fn begin(launched_at: Instant, first_launch: bool, cx: &mut App) {
    let elapsed = cx
        .background_executor()
        .now()
        .saturating_duration_since(launched_at);
    cx.set_global(SplashController {
        launched_at,
        first_launch,
        usable_at: None,
        presentation: Presentation::Hidden,
        phase_label: false,
        shown_at: None,
        window: None,
        dismissed: false,
    });
    schedule(cx, SHOW_AFTER.saturating_sub(elapsed));
    schedule(cx, PHASE_AFTER.saturating_sub(elapsed));
}

/// Records workspace usable before any splash close work, then schedules the grace close.
pub fn note_workspace_usable(cx: &mut App) {
    settle_usable(cx, true);
}

fn settle_usable(cx: &mut App, record_metric: bool) {
    let (launched_at, already) = {
        let Some(controller) = cx.try_global::<SplashController>() else {
            return;
        };
        (
            controller.launched_at,
            controller.usable_at.is_some() || controller.dismissed,
        )
    };
    if already {
        return;
    }
    if record_metric {
        moon_metrics::mark(moon_metrics::Mark::WorkspaceUsable);
    }
    let elapsed = cx
        .background_executor()
        .now()
        .saturating_duration_since(launched_at);
    cx.global_mut::<SplashController>().usable_at = Some(elapsed);

    let decision = decision_now(cx);
    let wait = match decision.dismiss_at {
        Some(dismiss_at) if decision.presentation != Presentation::Hidden => {
            dismiss_at.saturating_sub(elapsed)
        }
        _ => Duration::ZERO,
    };
    schedule(cx, wait);
}

pub fn is_showing(cx: &App) -> bool {
    cx.try_global::<SplashController>()
        .is_some_and(|controller| controller.window.is_some() && !controller.dismissed)
}

pub fn current_presentation(cx: &App) -> Presentation {
    cx.try_global::<SplashController>()
        .map(|controller| controller.presentation)
        .unwrap_or(Presentation::Hidden)
}

struct SplashController {
    launched_at: Instant,
    first_launch: bool,
    usable_at: Option<Duration>,
    presentation: Presentation,
    phase_label: bool,
    shown_at: Option<Duration>,
    window: Option<WindowHandle<SplashView>>,
    dismissed: bool,
}

impl Global for SplashController {}

struct SplashView {
    sparkle: Option<LoopLease>,
}

impl SplashView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let presentation = cx.global::<SplashController>().presentation;
        let sparkle = if presentation == Presentation::Moonrise {
            LoopBudget::acquire(window, cx, LoopKind::SplashSparkle)
        } else {
            None
        };
        Self { sparkle }
    }
}

impl Render for SplashView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(sparkle) = &self.sparkle {
            sparkle.request_frame_if_due(window);
        }
        let (presentation, phase_label, shown_at, launched_at) = {
            let controller = cx.global::<SplashController>();
            (
                controller.presentation,
                controller.phase_label,
                controller.shown_at.unwrap_or(Duration::ZERO),
                controller.launched_at,
            )
        };
        let now = cx
            .background_executor()
            .now()
            .saturating_duration_since(launched_at);
        let since_show = now.saturating_sub(shown_at);
        let travel = moonrise_offset(since_show, presentation);
        if travel > 0.0 {
            window.request_animation_frame();
        }
        let palette = palette(cx);
        let animate_stars = self.sparkle.is_some();

        let mut stars = Vec::new();
        if palette.stars {
            for (index, (x, y, diameter)) in STARFIELD.iter().enumerate() {
                stars.push(
                    div()
                        .absolute()
                        .left(px(*x))
                        .top(px(*y))
                        .w(px(*diameter))
                        .h(px(*diameter))
                        .rounded_full()
                        .bg(palette
                            .rim
                            .opacity(star_opacity(index, since_show, animate_stars))),
                );
            }
        }

        let mark_top = MARK_TOP + travel;
        let wordmark_left = (SPLASH_WIDTH - WORDMARK_WIDTH) * 0.5;

        div()
            .id("moon-splash")
            .aria_label(SharedString::from("Moon is starting"))
            .relative()
            .size_full()
            .bg(palette.background)
            .children(stars)
            .child(
                div()
                    .absolute()
                    .left(px(MARK_LEFT - 20.0))
                    .top(px(mark_top - 16.0))
                    .w(px(MARK_SIZE + 40.0))
                    .h(px(MARK_SIZE + 40.0))
                    .rounded_full()
                    .bg(palette.rim.opacity(0.18)),
            )
            .child(
                img("images/moon_logo.svg")
                    .absolute()
                    .left(px(MARK_LEFT))
                    .top(px(mark_top))
                    .w(px(MARK_SIZE))
                    .h(px(MARK_SIZE))
                    .object_fit(ObjectFit::Contain),
            )
            .child(
                img("images/moon_wordmark.svg")
                    .absolute()
                    .left(px(wordmark_left))
                    .top(px(WORDMARK_TOP))
                    .w(px(WORDMARK_WIDTH))
                    .h(px(WORDMARK_HEIGHT))
                    .object_fit(ObjectFit::Contain),
            )
            .child(
                div()
                    .absolute()
                    .top(px(TAGLINE_TOP))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .font_family(SharedString::from("Instrument Serif"))
                    .italic()
                    .text_size(px(17.0))
                    .text_color(palette.muted)
                    .child("Code by moonlight."),
            )
            .when(phase_label, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(px(328.0))
                        .left(px(24.0))
                        .text_color(palette.muted)
                        .child("Waking the editor…"),
                )
            })
    }
}

struct Palette {
    background: gpui::Hsla,
    rim: gpui::Hsla,
    muted: gpui::Hsla,
    stars: bool,
}

fn palette(cx: &App) -> Palette {
    let daymoon = cx.has_global::<GlobalTheme>() && cx.theme().name.as_ref() == MOON_DAYMOON_THEME;
    if cx.has_global::<GlobalTheme>() {
        let theme = cx.theme();
        let moon = theme.moon();
        Palette {
            background: moon.surface_sunken,
            rim: moon.accent_human,
            muted: theme.colors().text_muted,
            stars: shows_stars(daymoon),
        }
    } else {
        Palette {
            background: gpui::rgb(0x07080d).into(),
            rim: gpui::rgb(0x9fb4ff).into(),
            muted: gpui::rgb(0x9aa0b4).into(),
            stars: true,
        }
    }
}

fn star_opacity(index: usize, since_show: Duration, animate: bool) -> f32 {
    if !animate {
        return 0.4;
    }
    let period = 2.4 + index as f32 * 0.25;
    let wave = (since_show.as_secs_f32() / period * std::f32::consts::TAU).sin() * 0.5 + 0.5;
    0.35 + wave * 0.65
}

fn decision_now(cx: &App) -> Decision {
    let (launched_at, usable_at, first_launch) = {
        let controller = cx.global::<SplashController>();
        (
            controller.launched_at,
            controller.usable_at,
            controller.first_launch,
        )
    };
    let now = cx
        .background_executor()
        .now()
        .saturating_duration_since(launched_at);
    decide(DecideInput {
        now,
        usable_at,
        first_launch,
        reduce_motion: cx.reduce_motion(),
    })
}

fn schedule(cx: &mut App, wait: Duration) {
    cx.spawn(async move |cx| {
        if !wait.is_zero() {
            cx.background_executor().timer(wait).await;
        }
        cx.update(poll);
    })
    .detach();
}

fn poll(cx: &mut App) {
    let Some(controller) = cx.try_global::<SplashController>() else {
        return;
    };
    if controller.dismissed {
        return;
    }
    let has_window = controller.window.is_some();
    let launched_at = controller.launched_at;
    let decision = decision_now(cx);
    let now = cx
        .background_executor()
        .now()
        .saturating_duration_since(launched_at);

    if decision.presentation == Presentation::Hidden {
        if has_window {
            dismiss(cx);
        }
        return;
    }
    if decision
        .dismiss_at
        .is_some_and(|dismiss_at| now >= dismiss_at)
    {
        dismiss(cx);
        return;
    }

    cx.global_mut::<SplashController>().presentation = decision.presentation;
    cx.global_mut::<SplashController>().phase_label = decision.phase_label;
    if !has_window {
        open_splash(cx);
        return;
    }
    let window = cx.global::<SplashController>().window;
    if let Some(window) = window
        && let Err(error) = window.update(cx, |_, _, cx| cx.notify())
    {
        log::error!("splash refresh failed: {error:#}");
    }
}

fn open_splash(cx: &mut App) {
    let launched_at = cx.global::<SplashController>().launched_at;
    let now = cx
        .background_executor()
        .now()
        .saturating_duration_since(launched_at);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(
            size(px(SPLASH_WIDTH), px(SPLASH_HEIGHT)),
            cx,
        )),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(SharedString::from("Moon is starting")),
            appears_transparent: true,
            traffic_light_position: Some(point(px(-100.0), px(-100.0))),
        }),
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_resizable: false,
        is_minimizable: false,
        is_movable: true,
        window_decorations: Some(WindowDecorations::Client),
        ..WindowOptions::default()
    };
    match cx.open_window(options, |window, cx| {
        cx.new(|cx| SplashView::new(window, cx))
    }) {
        Ok(window) => {
            let controller = cx.global_mut::<SplashController>();
            controller.window = Some(window);
            controller.shown_at = Some(now);
        }
        Err(error) => log::error!("failed to open splash: {error:#}"),
    }
}

fn dismiss(cx: &mut App) {
    let window = cx.global_mut::<SplashController>().window.take();
    cx.global_mut::<SplashController>().dismissed = true;
    cx.global_mut::<SplashController>().presentation = Presentation::Hidden;
    if let Some(window) = window
        && let Err(error) = window.update(cx, |_, window, _| window.remove_window())
    {
        log::error!("failed to close splash: {error:#}");
    }
}

#[cfg(test)]
fn note_usable_for_test(cx: &mut App) {
    settle_usable(cx, false);
}

#[cfg(test)]
fn percentile_95(samples: &mut [Duration]) -> Duration {
    assert!(!samples.is_empty());
    samples.sort_unstable();
    let index = samples.len() * 95 / 100;
    samples[index.min(samples.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(
        now_ms: u64,
        usable_ms: Option<u64>,
        first_launch: bool,
        reduce_motion: bool,
    ) -> DecideInput {
        DecideInput {
            now: Duration::from_millis(now_ms),
            usable_at: usable_ms.map(Duration::from_millis),
            first_launch,
            reduce_motion,
        }
    }

    #[test]
    fn warm_start_under_600ms_has_no_splash_or_brand_animation() {
        for first_launch in [false, true] {
            let decision = decide(input(700, Some(400), first_launch, false));
            assert_eq!(decision.presentation, Presentation::Hidden);
            assert!(decision.show_at.is_none());
            assert!(!decision.blocks_workspace);
        }
    }

    #[test]
    fn warm_start_over_600ms_is_abbreviated_and_releases_within_240ms() {
        let decision = decide(input(900, Some(900), false, false));
        assert_eq!(decision.presentation, Presentation::Abbreviated);
        assert_eq!(decision.show_at, Some(SHOW_AFTER));
        let dismiss_at = decision.dismiss_at.expect("dismiss");
        assert!(dismiss_at <= Duration::from_millis(900) + DISMISS_GRACE);
        assert_eq!(dismiss_at, Duration::from_millis(900) + DISMISS_GRACE);
        assert!(!decision.phase_label);
    }

    #[test]
    fn slow_first_launch_plays_moonrise_and_does_not_hold_past_usable_plus_240ms() {
        let decision = decide(input(1_000, Some(900), true, false));
        assert_eq!(decision.presentation, Presentation::Moonrise);
        assert!(decision.dismiss_at.unwrap() <= Duration::from_millis(900) + DISMISS_GRACE);
    }

    #[test]
    fn splash_stays_hidden_until_600ms_when_still_unusable() {
        let early = decide(input(599, None, true, false));
        assert_eq!(early.presentation, Presentation::Hidden);
        let due = decide(input(600, None, true, false));
        assert_eq!(due.presentation, Presentation::Moonrise);
        assert!(!due.phase_label);
        assert!(due.dismiss_at.is_none());
    }

    #[test]
    fn phase_label_replaces_the_timeline_after_1200ms() {
        let before = decide(input(1_199, None, true, false));
        assert!(!before.phase_label);
        let after = decide(input(1_200, None, false, false));
        assert!(after.phase_label);
        assert_eq!(after.presentation, Presentation::Abbreviated);
    }

    #[test]
    fn usable_at_600ms_counts_as_ready_and_skips_splash() {
        let decision = decide(input(600, Some(600), true, false));
        assert_eq!(decision.presentation, Presentation::Hidden);
    }

    #[test]
    fn reduce_motion_skips_moonrise_and_uses_the_shorter_crossfade() {
        let decision = decide(input(900, Some(800), true, true));
        assert_eq!(decision.presentation, Presentation::Abbreviated);
        assert_eq!(
            decision.dismiss_at,
            Some(Duration::from_millis(800) + REDUCED_DISMISS)
        );
        assert!(decision.dismiss_at.unwrap() <= Duration::from_millis(800) + DISMISS_GRACE);
    }

    #[test]
    fn daymoon_has_no_starfield() {
        assert!(!shows_stars(true));
        assert!(shows_stars(false));
    }

    #[test]
    fn moonrise_starts_below_the_horizon_and_settles() {
        assert_eq!(
            moonrise_offset(Duration::ZERO, Presentation::Moonrise),
            40.0
        );
        assert_eq!(moonrise_offset(MOONRISE, Presentation::Moonrise), 0.0);
        assert_eq!(
            moonrise_offset(Duration::ZERO, Presentation::Abbreviated),
            0.0
        );
    }

    #[test]
    fn unreadable_or_returning_history_is_not_moonrise() {
        for kind in [
            moon_metrics::StartupLaunchKind::Unreadable,
            moon_metrics::StartupLaunchKind::Returning,
        ] {
            assert!(!first_launch_from_kind(kind));
            let decision = decide(input(1_000, Some(900), first_launch_from_kind(kind), false));
            assert_eq!(decision.presentation, Presentation::Abbreviated);
        }
        assert!(first_launch_from_kind(
            moon_metrics::StartupLaunchKind::First
        ));
    }

    #[test]
    fn welcome_focus_is_usable_and_an_unready_tree_is_not() {
        assert!(frame_is_usable(UsableFrame {
            focused: true,
            roots_ready: None,
        }));
        assert!(frame_is_usable(UsableFrame {
            focused: false,
            roots_ready: None,
        }));
        assert!(frame_is_usable(UsableFrame {
            focused: true,
            roots_ready: Some(true),
        }));
        assert!(!frame_is_usable(UsableFrame {
            focused: true,
            roots_ready: Some(false),
        }));
        assert!(!frame_is_usable(UsableFrame {
            focused: false,
            roots_ready: Some(true),
        }));
    }

    #[test]
    fn splash_decision_microbench_stays_within_50ms() {
        const SAMPLES: usize = 200;
        let mut with_splash = Vec::with_capacity(SAMPLES);
        let mut baseline = Vec::with_capacity(SAMPLES);
        for index in 0..SAMPLES {
            let started = Instant::now();
            let decision = decide(input(
                400 + (index as u64 % 1_200),
                if index % 3 == 0 {
                    None
                } else {
                    Some(200 + (index as u64 % 900))
                },
                index % 2 == 0,
                index % 5 == 0,
            ));
            std::hint::black_box(decision.blocks_workspace);
            with_splash.push(started.elapsed());

            let started = Instant::now();
            let elapsed = Duration::from_millis(index as u64);
            std::hint::black_box(elapsed.saturating_add(Duration::from_millis(1)));
            baseline.push(started.elapsed());
            assert!(!decision.blocks_workspace);
        }
        let splash_p95 = percentile_95(&mut with_splash);
        let baseline_p95 = percentile_95(&mut baseline);
        let delta = splash_p95.saturating_sub(baseline_p95);
        assert!(
            splash_p95 <= MAX_STARTUP_OVERHEAD,
            "decision microbench {splash_p95:?} exceeded 50ms"
        );
        assert!(
            delta <= MAX_STARTUP_OVERHEAD,
            "decision microbench delta {delta:?} exceeded 50ms"
        );
    }

    fn pump(app: &gpui::TestApp) {
        let executor = app.background_executor().clone();
        while executor.tick() {}
    }

    #[test]
    fn scheduler_shows_splash_after_600ms_and_closes_by_usable_plus_240ms() {
        let mut app = gpui::TestApp::new();
        let launched_at = app.background_executor().now();
        app.update(|cx| begin(launched_at, true, cx));
        pump(&app);
        app.update(|cx| assert!(!is_showing(cx)));

        app.background_executor()
            .advance_clock(Duration::from_millis(599));
        pump(&app);
        app.update(|cx| {
            assert!(!is_showing(cx));
            assert_eq!(current_presentation(cx), Presentation::Hidden);
        });

        app.background_executor()
            .advance_clock(Duration::from_millis(1));
        pump(&app);
        app.update(|cx| {
            assert!(is_showing(cx));
            assert_eq!(current_presentation(cx), Presentation::Moonrise);
        });

        app.background_executor()
            .advance_clock(Duration::from_millis(100));
        app.update(|cx| note_usable_for_test(cx));
        pump(&app);
        app.update(|cx| assert!(is_showing(cx)));

        app.background_executor()
            .advance_clock(Duration::from_millis(239));
        pump(&app);
        app.update(|cx| assert!(is_showing(cx)));

        app.background_executor()
            .advance_clock(Duration::from_millis(1));
        pump(&app);
        app.update(|cx| {
            assert!(!is_showing(cx));
            assert_eq!(current_presentation(cx), Presentation::Hidden);
        });
    }

    #[test]
    fn scheduler_skips_splash_when_usable_before_600ms() {
        let mut app = gpui::TestApp::new();
        let launched_at = app.background_executor().now();
        app.update(|cx| begin(launched_at, false, cx));
        app.background_executor()
            .advance_clock(Duration::from_millis(200));
        app.update(|cx| note_usable_for_test(cx));
        pump(&app);
        app.background_executor()
            .advance_clock(Duration::from_millis(500));
        pump(&app);
        app.update(|cx| {
            assert!(!is_showing(cx));
            assert_eq!(current_presentation(cx), Presentation::Hidden);
        });
    }
}
