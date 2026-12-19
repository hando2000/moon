use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, ClickEvent, FocusHandle, Global, Hsla, KeyDownEvent, ObjectFit, Render,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowHandle, WindowKind,
    WindowOptions, img, point, size,
};
use theme::GlobalTheme;
use ui::{MoonDuration, MoonMarkVariant, PhaseLoader, moon_ease_progress, prelude::*};

const SPLASH_WIDTH: f32 = 560.0;
const SPLASH_HEIGHT: f32 = 360.0;
/// Card `radius-2xl`.
const SPLASH_RADIUS: f32 = 22.0;
const MARK_SIZE: f32 = 136.0;
const MARK_LEFT: f32 = 212.0;
const MARK_TOP: f32 = 72.0;
const HALO_SIZE: f32 = 176.0;
const HALO_LEFT: f32 = 192.0;
const HALO_TOP: f32 = 56.0;
/// The horizon arc overhangs the window by 40px on each side, like the card's `.hz`.
const HORIZON_LEFT: f32 = -40.0;
const HORIZON_TOP: f32 = 236.0;
const HORIZON_WIDTH: f32 = 640.0;
const HORIZON_HEIGHT: f32 = 40.0;
const WORDMARK_LEFT: f32 = 217.0;
const WORDMARK_TOP: f32 = 252.0;
const WORDMARK_WIDTH: f32 = 126.0;
const WORDMARK_HEIGHT: f32 = 30.0;
const TAGLINE_TOP: f32 = 294.0;
const FOOTER_INSET: f32 = 24.0;
const FOOTER_BOTTOM: f32 = 12.0;
const FOOTER_HEIGHT: f32 = 20.0;
/// Static background stars from the card: (left, top, diameter, opacity).
const STARFIELD: [(f32, f32, f32, f32); 7] = [
    (64.0, 48.0, 2.0, 0.45),
    (140.0, 120.0, 2.0, 0.45),
    (410.0, 40.0, 3.0, 0.7),
    (470.0, 150.0, 2.0, 0.45),
    (96.0, 190.0, 2.0, 0.45),
    (360.0, 200.0, 2.0, 0.45),
    (506.0, 84.0, 2.0, 0.45),
];

/// Splash appears only once startup has already taken this long (NFR-02, CR-21).
pub const SHOW_AFTER: Duration = Duration::from_millis(600);
/// The splash crossfades out over this long once the workspace is usable (07 §17.1).
pub const DISMISS_GRACE: Duration = MoonDuration::SMOOTH;
/// Reduce Motion uses the shorter crossfade from 07 §5.
pub const REDUCED_DISMISS: Duration = MoonDuration::REDUCED;
/// The phase line appears once startup passes 1.2s (UC-01 E1).
pub const PHASE_AFTER: Duration = Duration::from_millis(1_200);
/// After this long the phase line offers "Open without extensions" (card Splash states).
pub const SLOW_AFTER: Duration = Duration::from_millis(4_000);
/// After this long the footer also offers Show log and Quit (card Splash states).
pub const STALLED_AFTER: Duration = Duration::from_millis(15_000);
/// Moonrise travel. A ready app before this point keeps the final frame.
pub const MOONRISE: Duration = MoonDuration::MOONRISE;
/// The moon rises this far while it fades in (07 §17.1).
pub const MOONRISE_DISTANCE: f32 = 12.0;
/// Wordmark and tagline rise this far (07 §17.1).
pub const TEXT_RISE_DISTANCE: f32 = 6.0;
pub const HALO_DELAY: Duration = Duration::from_millis(160);
pub const HALO_FADE: Duration = MoonDuration::SLOW;
pub const WORDMARK_DELAY: Duration = Duration::from_millis(560);
pub const TAGLINE_DELAY: Duration = Duration::from_millis(600);
pub const TEXT_RISE: Duration = MoonDuration::SMOOTH;
pub const PHASE_FADE: Duration = MoonDuration::SWIFT;
/// The mark's stars sparkle once, after the moon has settled.
pub const SPARKLE_DELAY: Duration = Duration::from_millis(900);
pub const SPARKLE: Duration = Duration::from_millis(1_200);
/// Ceiling for the splash decision microbench. NFR-01 compares `startup.workspace_usable`
/// across two default-mode runs, with the splash path and without it.
pub const MAX_STARTUP_OVERHEAD: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    /// Usable before [`SHOW_AFTER`], or the clock has not reached it yet.
    Hidden,
    /// Warm start, or Reduce Motion: static moon, no Moonrise.
    Abbreviated,
    /// First launch that is still starting after 600ms.
    Moonrise,
}

/// The startup step the phase line names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SplashPhase {
    #[default]
    Waking,
    LoadingExtensions {
        loaded: usize,
        total: usize,
    },
    RestoringSession,
    StartingLanguageServers,
}

impl SplashPhase {
    pub fn label(self) -> SharedString {
        match self {
            Self::Waking => "Waking the editor…".into(),
            Self::LoadingExtensions { loaded, total } => {
                format!("Loading extensions… {loaded} of {total}").into()
            }
            Self::RestoringSession => "Restoring session…".into(),
            Self::StartingLanguageServers => "Starting language servers…".into(),
        }
    }
}

/// What a slow start offers next to the phase line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SlowStart {
    #[default]
    None,
    /// Past [`SLOW_AFTER`]: "Open without extensions".
    OfferEscape,
    /// Past [`STALLED_AFTER`]: the escape link plus Show log and Quit.
    Stalled,
}

pub fn slow_start(now: Duration) -> SlowStart {
    if now >= STALLED_AFTER {
        SlowStart::Stalled
    } else if now >= SLOW_AFTER {
        SlowStart::OfferEscape
    } else {
        SlowStart::None
    }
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
    /// When the window is removed. The crossfade runs from `usable_at` up to this point.
    pub dismiss_at: Option<Duration>,
    pub phase_label: bool,
    pub slow_start: SlowStart,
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
            slow_start: SlowStart::None,
            blocks_workspace: false,
        };
    }

    if now < SHOW_AFTER && usable_at.is_none() {
        return Decision {
            presentation: Presentation::Hidden,
            show_at: Some(SHOW_AFTER),
            dismiss_at: None,
            phase_label: false,
            slow_start: SlowStart::None,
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
    let slow_start = match usable_at {
        Some(_) => SlowStart::None,
        None => slow_start(now),
    };

    Decision {
        presentation,
        show_at: Some(SHOW_AFTER),
        dismiss_at,
        phase_label,
        slow_start,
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

/// How far below its resting place the moon is, `since_show` into Moonrise.
pub fn moonrise_offset(since_show: Duration, presentation: Presentation) -> f32 {
    if presentation != Presentation::Moonrise {
        return 0.0;
    }
    MOONRISE_DISTANCE * (1.0 - moon_ease_progress(since_show, MOONRISE))
}

/// Eased `0.0..=1.0` progress of a step that starts `delay` after the splash shows.
pub fn step_progress(since_show: Duration, delay: Duration, duration: Duration) -> f32 {
    match since_show.checked_sub(delay) {
        Some(elapsed) => moon_ease_progress(elapsed, duration),
        None => 0.0,
    }
}

/// Opacity of the mark's stars during their single sparkle (card `twinkle` keyframes).
pub fn sparkle_opacity(since_show: Duration) -> f32 {
    let Some(elapsed) = since_show.checked_sub(SPARKLE_DELAY) else {
        return 1.0;
    };
    let t = elapsed.as_secs_f32() / SPARKLE.as_secs_f32();
    if t >= 1.0 {
        return 1.0;
    }
    let keyframes = [(0.0, 1.0), (0.45, 0.35), (0.55, 0.5), (1.0, 1.0)];
    for pair in keyframes.windows(2) {
        let [(from_t, from_opacity), (to_t, to_opacity)] = [pair[0], pair[1]];
        if t <= to_t {
            let local = (t - from_t) / (to_t - from_t);
            return from_opacity + (to_opacity - from_opacity) * local;
        }
    }
    1.0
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
        phase: SplashPhase::Waking,
        phase_label_at: None,
        slow_start: SlowStart::None,
        failure: None,
        shown_at: None,
        closing_at: None,
        window: None,
        dismissed: false,
    });
    for threshold in [SHOW_AFTER, PHASE_AFTER, SLOW_AFTER, STALLED_AFTER] {
        schedule(cx, threshold.saturating_sub(elapsed));
    }
}

/// Records workspace usable before any splash close work, then starts the crossfade.
pub fn note_workspace_usable(cx: &mut App) {
    settle_usable(cx, true);
}

/// Names the startup step on the phase line. Does nothing once the splash is gone.
pub fn set_phase(phase: SplashPhase, cx: &mut App) {
    let window = {
        if !cx.has_global::<SplashController>() {
            return;
        }
        let controller = cx.global_mut::<SplashController>();
        if controller.dismissed || controller.phase == phase {
            return;
        }
        controller.phase = phase;
        controller.window
    };
    refresh(window, cx);
}

/// Callbacks for the splash buttons. The app owns logs, restarts and safe mode.
#[derive(Clone)]
pub struct SplashActions {
    pub show_log: Rc<dyn Fn(&mut App)>,
    pub open_without_extensions: Rc<dyn Fn(&mut App)>,
    pub start_in_safe_mode: Rc<dyn Fn(&mut App)>,
}

struct GlobalSplashActions(SplashActions);

impl Global for GlobalSplashActions {}

pub fn set_actions(actions: SplashActions, cx: &mut App) {
    cx.set_global(GlobalSplashActions(actions));
}

/// Turns the splash into the startup error state: the moon stays, the reason replaces the
/// tagline, and the footer offers Show log, Start in safe mode and Quit. The splash does not
/// close on its own after this.
///
/// Returns `false` when the splash clock was never armed or is already gone, so the caller
/// has to report the error some other way.
pub fn report_startup_error(reason: impl Into<SharedString>, cx: &mut App) -> bool {
    if !cx.has_global::<SplashController>() {
        return false;
    }
    let controller = cx.global_mut::<SplashController>();
    if controller.dismissed {
        return false;
    }
    controller.failure = Some(reason.into());
    controller.closing_at = None;
    if controller.presentation == Presentation::Hidden {
        controller.presentation = Presentation::Abbreviated;
    }
    let window = controller.window;
    match window {
        Some(window) => {
            if let Err(error) = window.update(cx, |view, window, cx| {
                window.activate_window();
                window.focus(&view.focus_handle, cx);
                cx.notify();
            }) {
                log::error!("failed to show the startup error on the splash: {error:#}");
                return false;
            }
        }
        None => {
            if !open_splash(cx) {
                return false;
            }
        }
    }
    true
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

fn settle_usable(cx: &mut App, record_metric: bool) {
    let (launched_at, already, failed) = {
        let Some(controller) = cx.try_global::<SplashController>() else {
            return;
        };
        (
            controller.launched_at,
            controller.usable_at.is_some() || controller.dismissed,
            controller.failure.is_some(),
        )
    };
    if already || failed {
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
    let window = cx.global::<SplashController>().window;
    let wait = match decision.dismiss_at {
        Some(dismiss_at) if decision.presentation != Presentation::Hidden => {
            if window.is_some() {
                let controller = cx.global_mut::<SplashController>();
                controller.closing_at = Some(elapsed);
                controller.phase_label_at = None;
            }
            dismiss_at.saturating_sub(elapsed)
        }
        _ => Duration::ZERO,
    };
    refresh(window, cx);
    schedule(cx, wait);
}

struct SplashController {
    launched_at: Instant,
    first_launch: bool,
    usable_at: Option<Duration>,
    presentation: Presentation,
    phase: SplashPhase,
    /// When the phase line started to fade in, measured from launch.
    phase_label_at: Option<Duration>,
    slow_start: SlowStart,
    failure: Option<SharedString>,
    shown_at: Option<Duration>,
    /// When the closing crossfade started, measured from launch.
    closing_at: Option<Duration>,
    window: Option<WindowHandle<SplashView>>,
    dismissed: bool,
}

impl Global for SplashController {}

/// One frame of the splash, independent of the clock. [`SplashView`] builds one from the
/// controller every frame; visual tests build them directly for each card cell.
#[derive(IntoElement, Clone, Debug)]
pub struct SplashScene {
    pub presentation: Presentation,
    pub reduce_motion: bool,
    pub since_show: Duration,
    /// The phase line, and how long it has been fading in.
    pub phase: Option<(SplashPhase, Duration)>,
    pub slow_start: SlowStart,
    pub failure: Option<SharedString>,
    /// How long the closing crossfade has run.
    pub closing: Option<Duration>,
    pub version: Option<SharedString>,
}

impl SplashScene {
    /// The settled cold-start frame: everything in place, no phase line.
    pub fn settled() -> Self {
        Self {
            presentation: Presentation::Abbreviated,
            reduce_motion: false,
            since_show: Duration::ZERO,
            phase: None,
            slow_start: SlowStart::None,
            failure: None,
            closing: None,
            version: None,
        }
    }

    fn animates(&self) -> bool {
        self.presentation == Presentation::Moonrise && !self.reduce_motion
    }

    /// Whether a later frame would look different, so the view keeps requesting frames.
    pub fn is_animating(&self) -> bool {
        let timeline = SPARKLE_DELAY + SPARKLE;
        let rising = self.animates() && self.failure.is_none() && self.since_show < timeline;
        let phase_fading = self
            .phase
            .is_some_and(|(_, visible_for)| visible_for < self.phase_fade());
        let closing = self
            .closing
            .is_some_and(|closing| closing < dismiss_grace(self.reduce_motion));
        rising || phase_fading || closing
    }

    fn phase_fade(&self) -> Duration {
        if self.reduce_motion {
            REDUCED_DISMISS
        } else {
            PHASE_FADE
        }
    }

    fn progress(&self, delay: Duration, duration: Duration) -> f32 {
        if self.animates() {
            step_progress(self.since_show, delay, duration)
        } else {
            1.0
        }
    }
}

impl RenderOnce for SplashScene {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let palette = Palette::new(cx);
        let variant = palette.variant;
        let failed = self.failure.is_some();

        let moon = self.progress(Duration::ZERO, MOONRISE);
        let halo = self.progress(HALO_DELAY, HALO_FADE);
        let wordmark = self.progress(WORDMARK_DELAY, TEXT_RISE);
        let tagline = self.progress(TAGLINE_DELAY, TEXT_RISE);
        let sparkle = if self.animates() && !failed && variant != MoonMarkVariant::Daymoon {
            sparkle_opacity(self.since_show)
        } else {
            1.0
        };
        let closing = self.closing.map_or(0.0, |closing| {
            let grace = dismiss_grace(self.reduce_motion);
            (closing.as_secs_f32() / grace.as_secs_f32()).clamp(0.0, 1.0)
        });

        let mark_top = MARK_TOP + MOONRISE_DISTANCE * (1.0 - moon);
        let halo_path = if failed {
            (variant != MoonMarkVariant::Eclipse).then_some("images/moon_splash_halo_error.svg")
        } else {
            halo_path(variant)
        };

        let stars = shows_stars(variant == MoonMarkVariant::Daymoon)
            .then(|| {
                STARFIELD.iter().map(|(left, top, diameter, opacity)| {
                    div()
                        .absolute()
                        .left(px(*left))
                        .top(px(*top))
                        .size(px(*diameter))
                        .rounded_full()
                        .bg(palette.star.opacity(*opacity))
                })
            })
            .into_iter()
            .flatten();

        let headline = match &self.failure {
            Some(reason) => div()
                .font_family(SharedString::from("Geist"))
                .text_size(px(13.0))
                .line_height(px(20.0))
                .text_color(palette.secondary)
                .child(reason.clone()),
            None => div()
                .font_family(SharedString::from("Instrument Serif"))
                .italic()
                .text_size(px(17.0))
                .line_height(px(20.0))
                .text_color(palette.secondary)
                .child("Code by moonlight."),
        };

        div()
            .id("moon-splash")
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(SPLASH_RADIUS))
            .bg(palette.background)
            .when_some(palette.outline, |this, outline| {
                this.border(px(1.5)).border_color(outline)
            })
            .opacity(1.0 - closing)
            .children(stars)
            .when_some(halo_path, |this, path| {
                this.child(
                    img(path)
                        .absolute()
                        .left(px(HALO_LEFT))
                        .top(px(HALO_TOP))
                        .size(px(HALO_SIZE))
                        .opacity(halo),
                )
            })
            .child(
                img(mark_path(variant))
                    .absolute()
                    .left(px(MARK_LEFT))
                    .top(px(mark_top))
                    .size(px(MARK_SIZE))
                    .object_fit(ObjectFit::Contain)
                    .opacity(moon),
            )
            .child(
                img(stars_path(variant))
                    .absolute()
                    .left(px(MARK_LEFT))
                    .top(px(mark_top))
                    .size(px(MARK_SIZE))
                    .object_fit(ObjectFit::Contain)
                    .opacity(moon * sparkle),
            )
            .child(
                img(horizon_path(variant))
                    .absolute()
                    .left(px(HORIZON_LEFT))
                    .top(px(HORIZON_TOP))
                    .w(px(HORIZON_WIDTH))
                    .h(px(HORIZON_HEIGHT))
                    .opacity(halo),
            )
            .child(
                img(wordmark_path(variant))
                    .absolute()
                    .left(px(WORDMARK_LEFT))
                    .top(px(WORDMARK_TOP + TEXT_RISE_DISTANCE * (1.0 - wordmark)))
                    .w(px(WORDMARK_WIDTH))
                    .h(px(WORDMARK_HEIGHT))
                    .object_fit(ObjectFit::Contain)
                    .opacity(wordmark),
            )
            .child(
                div()
                    .absolute()
                    .top(px(TAGLINE_TOP + TEXT_RISE_DISTANCE * (1.0 - tagline)))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .opacity(tagline)
                    .child(headline),
            )
            .child(self.footer(&palette))
    }
}

impl SplashScene {
    fn footer(&self, palette: &Palette) -> impl IntoElement {
        let footer = h_flex()
            .absolute()
            .left(px(FOOTER_INSET))
            .right(px(FOOTER_INSET))
            .bottom(px(FOOTER_BOTTOM))
            .h(px(FOOTER_HEIGHT))
            .gap_2()
            .font_family(SharedString::from("Geist"))
            .text_size(px(11.0))
            .line_height(px(16.0));

        if self.failure.is_some() {
            return footer
                .gap_1()
                .child(
                    div()
                        .text_color(palette.error)
                        .child("⊗ Moon couldn't start."),
                )
                .child(div().flex_1())
                .child(
                    Button::new("splash-show-log", "Show log")
                        .style(ButtonStyle::Secondary)
                        .size(ButtonSize::Small)
                        .on_click(|_: &ClickEvent, _, cx| run_action(cx, |a| &a.show_log)),
                )
                .child(
                    Button::new("splash-safe-mode", "Start in safe mode")
                        .style(ButtonStyle::Subtle)
                        .size(ButtonSize::Small)
                        .on_click(|_: &ClickEvent, _, cx| {
                            run_action(cx, |a| &a.start_in_safe_mode)
                        }),
                )
                .child(quit_button());
        }

        let phase_opacity = self.phase.map_or(0.0, |(_, visible_for)| {
            moon_ease_progress(visible_for, self.phase_fade())
        });
        let offers_escape = self.slow_start != SlowStart::None;

        footer
            .when_some(self.phase, |this, (phase, _)| {
                this.child(
                    h_flex()
                        .gap_2()
                        .opacity(phase_opacity)
                        .text_color(palette.tertiary)
                        .child(
                            PhaseLoader::new("splash-phase")
                                .size(px(12.0))
                                .aria_label(phase.label()),
                        )
                        .child(phase.label())
                        .when(offers_escape, |this| {
                            this.child("·").child(
                                div()
                                    .id("splash-open-without-extensions")
                                    .text_color(palette.link)
                                    .cursor_pointer()
                                    .child("Open without extensions")
                                    .on_click(|_, _, cx| {
                                        run_action(cx, |a| &a.open_without_extensions)
                                    }),
                            )
                        }),
                )
            })
            .child(div().flex_1())
            .when(self.slow_start == SlowStart::Stalled, |this| {
                this.child(
                    Button::new("splash-show-log", "Show log")
                        .style(ButtonStyle::Subtle)
                        .size(ButtonSize::Small)
                        .on_click(|_: &ClickEvent, _, cx| run_action(cx, |a| &a.show_log)),
                )
                .child(quit_button())
            })
            .when_some(self.version.clone(), |this, version| {
                this.child(
                    div()
                        .font_family(SharedString::from("Geist Mono"))
                        .font_weight(gpui::FontWeight::NORMAL)
                        .text_color(palette.disabled)
                        .child(version),
                )
            })
    }
}

fn quit_button() -> Button {
    Button::new("splash-quit", "Quit")
        .style(ButtonStyle::Subtle)
        .size(ButtonSize::Small)
        .on_click(|_: &ClickEvent, _, cx| cx.quit())
}

fn run_action(cx: &mut App, action: impl Fn(&SplashActions) -> &Rc<dyn Fn(&mut App)>) {
    let Some(actions) = cx.try_global::<GlobalSplashActions>() else {
        log::error!("splash action clicked before the app registered splash actions");
        return;
    };
    let action = action(&actions.0).clone();
    action(cx);
}

fn mark_path(variant: MoonMarkVariant) -> &'static str {
    match variant {
        MoonMarkVariant::Nocturne => "images/moon_splash_mark_nocturne.svg",
        MoonMarkVariant::Daymoon => "images/moon_splash_mark_daymoon.svg",
        MoonMarkVariant::Eclipse => "images/moon_splash_mark_eclipse.svg",
    }
}

fn stars_path(variant: MoonMarkVariant) -> &'static str {
    match variant {
        MoonMarkVariant::Nocturne => "images/moon_splash_stars_nocturne.svg",
        MoonMarkVariant::Daymoon => "images/moon_splash_stars_daymoon.svg",
        MoonMarkVariant::Eclipse => "images/moon_splash_stars_eclipse.svg",
    }
}

/// Eclipse has no glow (card Splash, Theme).
fn halo_path(variant: MoonMarkVariant) -> Option<&'static str> {
    match variant {
        MoonMarkVariant::Nocturne => Some("images/moon_splash_halo_nocturne.svg"),
        MoonMarkVariant::Daymoon => Some("images/moon_splash_halo_daymoon.svg"),
        MoonMarkVariant::Eclipse => None,
    }
}

fn horizon_path(variant: MoonMarkVariant) -> &'static str {
    match variant {
        MoonMarkVariant::Nocturne => "images/moon_splash_horizon_nocturne.svg",
        MoonMarkVariant::Daymoon => "images/moon_splash_horizon_daymoon.svg",
        MoonMarkVariant::Eclipse => "images/moon_splash_horizon_eclipse.svg",
    }
}

fn wordmark_path(variant: MoonMarkVariant) -> &'static str {
    match variant {
        MoonMarkVariant::Nocturne => "images/moon_wordmark.svg",
        MoonMarkVariant::Daymoon => "images/moon_wordmark_daymoon.svg",
        MoonMarkVariant::Eclipse => "images/moon_wordmark_eclipse.svg",
    }
}

struct SplashView {
    focus_handle: FocusHandle,
}

impl Render for SplashView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scene = scene_now(cx);
        if scene.is_animating() {
            window.request_animation_frame();
        }
        let failed = scene.failure.is_some();
        div()
            .id("moon-splash-window")
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(|event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "enter" && current_failure(cx) {
                    run_action(cx, |a| &a.show_log);
                }
            })
            .aria_label(SharedString::from(if failed {
                "Moon couldn't start"
            } else {
                "Moon is starting"
            }))
            .child(scene)
    }
}

fn current_failure(cx: &App) -> bool {
    cx.try_global::<SplashController>()
        .is_some_and(|controller| controller.failure.is_some())
}

fn scene_now(cx: &App) -> SplashScene {
    let controller = cx.global::<SplashController>();
    let now = cx
        .background_executor()
        .now()
        .saturating_duration_since(controller.launched_at);
    let shown_at = controller.shown_at.unwrap_or(now);
    let version = release_channel::AppVersion::global(cx);
    SplashScene {
        presentation: controller.presentation,
        reduce_motion: cx.reduce_motion(),
        since_show: now.saturating_sub(shown_at),
        phase: controller
            .phase_label_at
            .map(|label_at| (controller.phase, now.saturating_sub(label_at))),
        slow_start: controller.slow_start,
        failure: controller.failure.clone(),
        closing: controller
            .closing_at
            .map(|closing_at| now.saturating_sub(closing_at)),
        version: Some(format!("v{}.{}.{}", version.major, version.minor, version.patch).into()),
    }
}

struct Palette {
    variant: MoonMarkVariant,
    background: Hsla,
    outline: Option<Hsla>,
    star: Hsla,
    secondary: Hsla,
    tertiary: Hsla,
    disabled: Hsla,
    link: Hsla,
    error: Hsla,
}

impl Palette {
    fn new(cx: &App) -> Self {
        if !cx.has_global::<GlobalTheme>() {
            return Self {
                variant: MoonMarkVariant::Nocturne,
                background: gpui::rgb(0x07080d).into(),
                outline: None,
                star: gpui::rgb(0xb9b6ad).into(),
                secondary: gpui::rgb(0x9aa0b4).into(),
                tertiary: gpui::rgb(0x6f7487).into(),
                disabled: gpui::rgb(0x4a4f60).into(),
                link: gpui::rgb(0x9fb4ff).into(),
                error: gpui::rgb(0xff7a85).into(),
            };
        }
        let variant = MoonMarkVariant::for_theme(cx);
        let theme = cx.theme();
        let colors = theme.colors();
        Self {
            variant,
            background: theme.moon().surface_sunken,
            outline: (variant == MoonMarkVariant::Eclipse).then_some(colors.border),
            star: gpui::rgb(0xb9b6ad).into(),
            secondary: colors.text_muted,
            tertiary: colors.text_placeholder,
            disabled: colors.text_disabled,
            link: colors.text_accent,
            error: theme.status().error,
        }
    }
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

fn refresh(window: Option<WindowHandle<SplashView>>, cx: &mut App) {
    if let Some(window) = window
        && let Err(error) = window.update(cx, |_, _, cx| cx.notify())
    {
        log::error!("splash refresh failed: {error:#}");
    }
}

fn poll(cx: &mut App) {
    let Some(controller) = cx.try_global::<SplashController>() else {
        return;
    };
    if controller.dismissed {
        return;
    }
    let has_window = controller.window.is_some();
    let failed = controller.failure.is_some();
    let launched_at = controller.launched_at;
    let decision = decision_now(cx);
    let now = cx
        .background_executor()
        .now()
        .saturating_duration_since(launched_at);

    if failed {
        let window = cx.global::<SplashController>().window;
        refresh(window, cx);
        return;
    }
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

    let controller = cx.global_mut::<SplashController>();
    controller.presentation = decision.presentation;
    controller.slow_start = decision.slow_start;
    if decision.phase_label {
        controller.phase_label_at.get_or_insert(now);
    }
    if !has_window {
        open_splash(cx);
        return;
    }
    let window = cx.global::<SplashController>().window;
    refresh(window, cx);
}

fn open_splash(cx: &mut App) -> bool {
    let (launched_at, failed) = {
        let controller = cx.global::<SplashController>();
        (controller.launched_at, controller.failure.is_some())
    };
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
        // The startup error needs the keyboard for ↵ Show log; a normal splash never
        // takes focus from the workspace opening behind it.
        focus: failed,
        show: true,
        kind: WindowKind::PopUp,
        is_resizable: false,
        is_minimizable: false,
        is_movable: true,
        // Transparent so the rounded card and the closing crossfade show what is behind.
        window_background: WindowBackgroundAppearance::Transparent,
        window_decorations: Some(WindowDecorations::Client),
        ..WindowOptions::default()
    };
    match cx.open_window(options, |window, cx| {
        cx.new(|cx| {
            let focus_handle = cx.focus_handle();
            if failed {
                window.focus(&focus_handle, cx);
            }
            SplashView { focus_handle }
        })
    }) {
        Ok(window) => {
            let controller = cx.global_mut::<SplashController>();
            controller.window = Some(window);
            controller.shown_at = Some(now);
            true
        }
        Err(error) => {
            log::error!("failed to open splash: {error:#}");
            false
        }
    }
}

fn dismiss(cx: &mut App) {
    let controller = cx.global_mut::<SplashController>();
    let window = controller.window.take();
    controller.dismissed = true;
    controller.presentation = Presentation::Hidden;
    controller.closing_at = None;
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
            MOONRISE_DISTANCE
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

    #[test]
    fn slow_start_offers_the_escape_after_4s_and_log_after_15s() {
        assert_eq!(
            decide(input(3_999, None, true, false)).slow_start,
            SlowStart::None
        );
        assert_eq!(
            decide(input(4_000, None, true, false)).slow_start,
            SlowStart::OfferEscape
        );
        assert_eq!(
            decide(input(15_000, None, true, false)).slow_start,
            SlowStart::Stalled
        );
        assert_eq!(
            decide(input(16_000, Some(15_900), true, false)).slow_start,
            SlowStart::None
        );
    }

    #[test]
    fn phase_labels_match_the_card() {
        assert_eq!(SplashPhase::Waking.label().as_ref(), "Waking the editor…");
        assert_eq!(
            SplashPhase::LoadingExtensions {
                loaded: 21,
                total: 38
            }
            .label()
            .as_ref(),
            "Loading extensions… 21 of 38"
        );
        assert_eq!(
            SplashPhase::RestoringSession.label().as_ref(),
            "Restoring session…"
        );
    }

    #[test]
    fn timeline_steps_follow_their_delays() {
        assert_eq!(
            step_progress(Duration::from_millis(559), WORDMARK_DELAY, TEXT_RISE),
            0.0
        );
        assert_eq!(
            step_progress(WORDMARK_DELAY + TEXT_RISE, WORDMARK_DELAY, TEXT_RISE),
            1.0
        );
        assert_eq!(step_progress(HALO_DELAY, HALO_DELAY, HALO_FADE), 0.0);
        assert_eq!(
            step_progress(HALO_DELAY + HALO_FADE, HALO_DELAY, HALO_FADE),
            1.0
        );
    }

    #[test]
    fn stars_sparkle_once_and_rest_at_full_opacity() {
        assert_eq!(sparkle_opacity(Duration::ZERO), 1.0);
        let dimmest = sparkle_opacity(SPARKLE_DELAY + SPARKLE.mul_f32(0.45));
        assert!((dimmest - 0.35).abs() < 0.001);
        assert_eq!(sparkle_opacity(SPARKLE_DELAY + SPARKLE), 1.0);
        assert_eq!(sparkle_opacity(Duration::from_secs(60)), 1.0);
    }

    #[test]
    fn scenes_stop_animating_once_settled() {
        let mut scene = SplashScene::settled();
        assert!(!scene.is_animating());
        scene.presentation = Presentation::Moonrise;
        assert!(scene.is_animating());
        scene.since_show = SPARKLE_DELAY + SPARKLE;
        assert!(!scene.is_animating());
        scene.reduce_motion = true;
        scene.since_show = Duration::ZERO;
        assert!(!scene.is_animating());
        scene.closing = Some(Duration::from_millis(60));
        assert!(scene.is_animating());
        scene.closing = Some(REDUCED_DISMISS);
        assert!(!scene.is_animating());
    }

    #[test]
    fn startup_error_shows_at_once_and_does_not_close_when_usable() {
        let mut app = gpui::TestApp::new();
        let launched_at = app.background_executor().now();
        app.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            begin(launched_at, true, cx);
        });
        app.background_executor()
            .advance_clock(Duration::from_millis(100));
        app.update(|cx| assert!(report_startup_error("An extension failed to load", cx)));
        pump(&app);
        app.update(|cx| assert!(is_showing(cx)));
        app.background_executor()
            .advance_clock(Duration::from_secs(1));
        app.update(|cx| note_usable_for_test(cx));
        app.background_executor()
            .advance_clock(Duration::from_secs(20));
        pump(&app);
        app.update(|cx| assert!(is_showing(cx)));
    }

    #[test]
    fn startup_error_without_an_armed_splash_is_left_to_the_caller() {
        let mut app = gpui::TestApp::new();
        app.update(|cx| assert!(!report_startup_error("broken", cx)));
    }
}
