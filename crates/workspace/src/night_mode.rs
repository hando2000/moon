#[cfg(any(test, feature = "test-support"))]
use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, AnyWindowHandle, App, ElementId, Entity, Global,
    IntoElement, Styled, Window, div, px,
};
use moon_actions::workspace::ToggleNightMode;
use moon_notify::{Notice, NoticeId, NoticeKind, NoticeSource, RouteContext};
use settings::Settings as _;
use smallvec::SmallVec;
use theme::ActiveTheme as _;
use ui::{MoonDuration, MoonEasing};

use crate::{
    AppState, Workspace,
    toast_stack::{self, moon_notify},
    workspace_settings::TabBarSettings,
};

/// First-entry toast. Night mode is Zen (07 §4), not a theme switch.
pub const INTRO_COPY: &str = "Night mode — only the code is lit. Press Esc twice to return.";

const HELD_BIT: u64 = 1 << 63;
/// Opacity of code outside the current scope. The current line stays at full contrast.
const SURROUNDINGS_OPACITY: f32 = 0.45;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NightModeSettings {
    pub full_screen: bool,
    pub dim_surroundings: bool,
    pub center_layout: bool,
    pub show_line_numbers: bool,
    pub hold_notifications: bool,
}

impl Default for NightModeSettings {
    fn default() -> Self {
        Self {
            full_screen: true,
            dim_surroundings: true,
            center_layout: true,
            show_line_numbers: true,
            hold_notifications: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChromeTransition {
    pub duration: Duration,
    /// Enter and exit use `ease.tide` when motion is allowed. Reduce Motion is a flat crossfade.
    pub easing_tide: bool,
}

pub fn chrome_transition(entering: bool, reduce_motion: bool) -> ChromeTransition {
    if reduce_motion {
        ChromeTransition {
            duration: MoonDuration::REDUCED_CROSSFADE,
            easing_tide: false,
        }
    } else if entering {
        ChromeTransition {
            duration: MoonDuration::SLOW,
            easing_tide: true,
        }
    } else {
        ChromeTransition {
            duration: MoonDuration::SMOOTH,
            easing_tide: true,
        }
    }
}

/// `None` means surroundings stay at full opacity: night mode is off, the setting is off,
/// Increase Contrast is on, or the theme is Eclipse.
pub fn dim_surroundings_opacity(
    active: bool,
    enabled: bool,
    increase_contrast: bool,
    eclipse: bool,
) -> Option<f32> {
    if active && enabled && !increase_contrast && !eclipse {
        Some(SURROUNDINGS_OPACITY)
    } else {
        None
    }
}

/// What to do with a window night mode asked to enter fullscreen.
/// The AppKit mask lags the request, so exit cannot look at the mask alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullscreenExit {
    /// The mask is already on: toggle it off now.
    ToggleOff,
    /// The request is still in flight: toggle once when the mask turns on.
    WaitUntilMaskOn,
    /// Night mode did not request this window.
    Leave,
}

pub fn fullscreen_exit(requested: bool, mask_on: bool) -> FullscreenExit {
    if !requested {
        FullscreenExit::Leave
    } else if mask_on {
        FullscreenExit::ToggleOff
    } else {
        FullscreenExit::WaitUntilMaskOn
    }
}

#[derive(Clone, Copy)]
struct ChromeFade {
    from: f32,
    to: f32,
    started: Instant,
    duration: Duration,
    easing_tide: bool,
}

struct RequestedFullscreen {
    window: AnyWindowHandle,
    exit_when_mask_on: bool,
}

struct NightMode {
    active: bool,
    escape_armed: bool,
    intro_shown: bool,
    settings: NightModeSettings,
    held: Vec<(NoticeId, Notice)>,
    next_held_id: u64,
    satellite: bool,
    fullscreen_windows: Vec<RequestedFullscreen>,
    /// Settled chrome opacity. `1` is the day chrome, `0` is fully hidden.
    chrome_opacity: f32,
    fade: Option<ChromeFade>,
    /// Bumps the fade element id so a new transition does not reuse a finished one.
    fade_generation: u64,
}

impl Default for NightMode {
    fn default() -> Self {
        Self {
            active: false,
            escape_armed: false,
            intro_shown: false,
            settings: NightModeSettings::default(),
            held: Vec::new(),
            next_held_id: 1,
            satellite: false,
            fullscreen_windows: Vec::new(),
            chrome_opacity: 1.0,
            fade: None,
            fade_generation: 0,
        }
    }
}

impl Global for NightMode {}

pub fn init(cx: &mut App) {
    if !cx.has_global::<NightMode>() {
        cx.set_global(NightMode::default());
    }
    cx.on_action(|_: &ToggleNightMode, cx| {
        toggle(cx);
        cx.stop_propagation();
    });
}

pub fn toggle(cx: &mut App) {
    ensure(cx);
    if is_active(cx) {
        exit(cx);
    } else {
        enter(cx);
    }
}

pub fn is_active(cx: &App) -> bool {
    cx.try_global::<NightMode>().is_some_and(|mode| mode.active)
}

pub fn escape_armed(cx: &App) -> bool {
    cx.try_global::<NightMode>()
        .is_some_and(|mode| mode.escape_armed)
}

pub fn hides_chrome(cx: &App) -> bool {
    is_active(cx)
}

/// Chrome leaves the layout once the fade has reached hidden. During the fade it stays put and only changes opacity.
pub fn omits_chrome(cx: &App) -> bool {
    is_active(cx) && chrome_opacity(cx) <= 0.001
}

pub fn chrome_is_fading(cx: &App) -> bool {
    cx.try_global::<NightMode>()
        .is_some_and(|mode| mode.fade.is_some())
}

pub fn chrome_opacity(cx: &App) -> f32 {
    let Some(mode) = cx.try_global::<NightMode>() else {
        return 1.0;
    };
    let Some(fade) = mode.fade else {
        return mode.chrome_opacity;
    };
    let elapsed = cx
        .background_executor()
        .now()
        .saturating_duration_since(fade.started);
    let raw = if fade.duration.is_zero() {
        1.0
    } else {
        (elapsed.as_secs_f32() / fade.duration.as_secs_f32()).clamp(0.0, 1.0)
    };
    let eased = if fade.easing_tide {
        MoonEasing::Tide.curve()(raw)
    } else {
        raw
    };
    fade.from + (fade.to - fade.from) * eased
}

/// Drops a finished fade before the frame that should show the settled chrome.
pub fn sync_chrome_fade(cx: &mut App) {
    let Some(fade) = cx.try_global::<NightMode>().and_then(|mode| mode.fade) else {
        return;
    };
    let elapsed = cx
        .background_executor()
        .now()
        .saturating_duration_since(fade.started);
    let done = fade.duration.is_zero() || elapsed >= fade.duration;
    if done {
        let mode = cx.global_mut::<NightMode>();
        mode.chrome_opacity = fade.to;
        mode.fade = None;
    }
}

/// Invisible clock. GPUI only schedules fade frames from layout, including linear reduced-motion crossfades.
pub fn chrome_fade_driver(cx: &App) -> AnyElement {
    let Some(mode) = cx.try_global::<NightMode>() else {
        return div().into_any_element();
    };
    let Some(fade) = mode.fade else {
        return div().into_any_element();
    };
    let generation = mode.fade_generation;
    let easing_tide = fade.easing_tide;
    div()
        .absolute()
        .w(px(0.))
        .h(px(0.))
        .with_animation(
            ElementId::NamedInteger("night-chrome".into(), generation),
            Animation::new(fade.duration).with_easing(move |progress| {
                if easing_tide {
                    MoonEasing::Tide.curve()(progress)
                } else {
                    progress
                }
            }),
            |element, _delta| element,
        )
        .into_any_element()
}

/// Opacity for code outside the current line. `None` keeps every line at full contrast.
pub fn surroundings_opacity(cx: &App) -> Option<f32> {
    let mode = cx.try_global::<NightMode>()?;
    let eclipse = cx.theme().name.as_ref() == theme::MOON_ECLIPSE_THEME;
    dim_surroundings_opacity(
        mode.active,
        mode.settings.dim_surroundings,
        cx.accessibility_options().increase_contrast,
        eclipse,
    )
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static PAINTED_DIM_ROWS: RefCell<Vec<(u32, f32)>> = const { RefCell::new(Vec::new()) };
}

pub fn note_surroundings_paint(row: u32, opacity: f32) {
    #[cfg(any(test, feature = "test-support"))]
    PAINTED_DIM_ROWS.with(|rows| rows.borrow_mut().push((row, opacity)));
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = (row, opacity);
}

#[cfg(any(test, feature = "test-support"))]
pub fn painted_dim_rows() -> Vec<(u32, f32)> {
    PAINTED_DIM_ROWS.with(|rows| rows.borrow().clone())
}

#[cfg(any(test, feature = "test-support"))]
pub fn reset_painted_dim_rows() {
    PAINTED_DIM_ROWS.with(|rows| rows.borrow_mut().clear());
}

pub fn center_layout(cx: &App) -> bool {
    cx.try_global::<NightMode>()
        .is_some_and(|mode| mode.active && mode.settings.center_layout)
}

pub fn shows_satellite(cx: &App) -> bool {
    cx.try_global::<NightMode>()
        .is_some_and(|mode| mode.active && mode.satellite)
}

pub fn show_line_numbers(cx: &App) -> bool {
    match cx.try_global::<NightMode>() {
        Some(mode) if mode.active => mode.settings.show_line_numbers,
        _ => true,
    }
}

pub fn set_settings(cx: &mut App, settings: NightModeSettings) {
    ensure(cx);
    cx.global_mut::<NightMode>().settings = settings;
}

/// Consumes Escape while night mode is on. The second press leaves night mode.
pub fn handle_escape(cx: &mut App) -> bool {
    if !is_active(cx) {
        return false;
    }
    if escape_armed(cx) {
        exit(cx);
    } else {
        cx.global_mut::<NightMode>().escape_armed = true;
    }
    true
}

/// True when night mode keeps this notice off the toast stack until exit.
pub(crate) fn wants_hold(cx: &App, notice: &Notice) -> bool {
    let Some(mode) = cx.try_global::<NightMode>() else {
        return false;
    };
    if !mode.active || !mode.settings.hold_notifications {
        return false;
    }
    !matches!(notice.kind, NoticeKind::Error | NoticeKind::AgentError)
}

/// Stores a notice [`wants_hold`] already accepted. The id is not a hub id.
pub(crate) fn hold(cx: &mut App, notice: Notice) -> NoticeId {
    ensure(cx);
    let mode = cx.global_mut::<NightMode>();
    if notice.kind == NoticeKind::AgentNeedsYou {
        mode.satellite = true;
    }
    let id = NoticeId(mode.next_held_id | HELD_BIT);
    mode.next_held_id = mode.next_held_id.saturating_add(1);
    mode.held.push((id, notice));
    id
}

pub fn retract_held(cx: &mut App, id: NoticeId) -> bool {
    let Some(mode) = cx.try_global::<NightMode>() else {
        return false;
    };
    if id.0 & HELD_BIT == 0 || !mode.held.iter().any(|(held_id, _)| *held_id == id) {
        return false;
    }
    cx.global_mut::<NightMode>()
        .held
        .retain(|(held_id, _)| *held_id != id);
    refresh_satellite(cx);
    true
}

fn ensure(cx: &mut App) {
    if !cx.has_global::<NightMode>() {
        cx.set_global(NightMode::default());
    }
}

fn enter(cx: &mut App) {
    cx.global_mut::<NightMode>().active = true;
    cx.global_mut::<NightMode>().escape_armed = false;
    let show_intro = !cx.global::<NightMode>().intro_shown;
    if show_intro {
        cx.global_mut::<NightMode>().intro_shown = true;
    }
    start_chrome_fade(true, cx);
    sync_chrome(cx);
    if show_intro {
        toast_stack::post_notice_with_context(cx, intro_notice(cx), RouteContext::default());
    }
}

fn exit(cx: &mut App) {
    cx.global_mut::<NightMode>().active = false;
    cx.global_mut::<NightMode>().escape_armed = false;
    cx.global_mut::<NightMode>().satellite = false;
    start_chrome_fade(false, cx);
    sync_chrome(cx);
    let held = std::mem::take(&mut cx.global_mut::<NightMode>().held);
    for (_, notice) in held {
        toast_stack::post_notice(cx, notice);
    }
}

fn start_chrome_fade(entering: bool, cx: &mut App) {
    let transition = chrome_transition(entering, cx.reduce_motion());
    let from = chrome_opacity(cx);
    let to = if entering { 0.0 } else { 1.0 };
    let started = cx.background_executor().now();
    let mode = cx.global_mut::<NightMode>();
    mode.fade_generation = mode.fade_generation.wrapping_add(1);
    mode.chrome_opacity = from;
    mode.fade = Some(ChromeFade {
        from,
        to,
        started,
        duration: transition.duration,
        easing_tide: transition.easing_tide,
    });
}

fn refresh_satellite(cx: &mut App) {
    let satellite = {
        let mode = cx.global::<NightMode>();
        mode.active
            && mode
                .held
                .iter()
                .any(|(_, notice)| notice.kind == NoticeKind::AgentNeedsYou)
    };
    cx.global_mut::<NightMode>().satellite = satellite;
}

fn intro_notice(cx: &App) -> Notice {
    Notice {
        source: NoticeSource::Moon,
        kind: NoticeKind::Info,
        title: INTRO_COPY.into(),
        body: None,
        actions: SmallVec::new(),
        dedupe_key: Some("night-mode-intro".into()),
        target: None,
        created_at: cx.background_executor().now(),
    }
}

fn sync_chrome(cx: &mut App) {
    if AppState::try_global(cx).is_none() {
        return;
    }
    // `cancel` is already inside `Workspace::update`. Touching that entity here panics;
    // the defer runs after the lease is returned.
    cx.defer(|cx| apply_chrome(cx));
}

fn apply_chrome(cx: &mut App) {
    let active = is_active(cx);
    let full_screen = cx
        .try_global::<NightMode>()
        .is_some_and(|mode| mode.settings.full_screen)
        && active;
    let Some(app_state) = AppState::try_global(cx) else {
        return;
    };
    let windows: Vec<(AnyWindowHandle, Entity<Workspace>)> = app_state
        .workspace_store
        .read(cx)
        .workspaces_with_windows()
        .filter_map(|(window, workspace)| workspace.upgrade().map(|workspace| (window, workspace)))
        .collect();

    for (window, workspace) in windows {
        workspace.update(cx, |workspace, cx| {
            for pane in workspace.panes() {
                let pane = pane.clone();
                pane.update(cx, |pane, cx| {
                    if active {
                        pane.set_should_display_tab_bar(|_, cx| {
                            !omits_chrome(cx) && TabBarSettings::get_global(cx).show
                        });
                    } else {
                        pane.set_should_display_tab_bar(|_, cx| {
                            TabBarSettings::get_global(cx).show
                        });
                    }
                    cx.notify();
                });
            }
            cx.notify();
        });
        if full_screen {
            let already_requested = cx
                .global::<NightMode>()
                .fullscreen_windows
                .iter()
                .any(|entry| entry.window == window);
            if already_requested {
                if let Some(entry) = cx
                    .global_mut::<NightMode>()
                    .fullscreen_windows
                    .iter_mut()
                    .find(|entry| entry.window == window)
                {
                    entry.exit_when_mask_on = false;
                }
            } else {
                let turned_on = match window.update(cx, |_, window, _| {
                    if window.is_fullscreen() {
                        false
                    } else {
                        window.toggle_fullscreen();
                        true
                    }
                }) {
                    Ok(turned_on) => turned_on,
                    Err(error) => {
                        log::error!("failed to enter night mode full screen: {error:#}");
                        false
                    }
                };
                if turned_on {
                    cx.global_mut::<NightMode>()
                        .fullscreen_windows
                        .push(RequestedFullscreen {
                            window,
                            exit_when_mask_on: false,
                        });
                }
            }
        }
    }

    if !active {
        let windows = std::mem::take(&mut cx.global_mut::<NightMode>().fullscreen_windows);
        let mut still_waiting = Vec::new();
        for entry in windows {
            let mask_on = match entry
                .window
                .update(cx, |_, window, _| window.is_fullscreen())
            {
                Ok(mask_on) => mask_on,
                Err(error) => {
                    log::error!("failed to read night mode full screen: {error:#}");
                    false
                }
            };
            match fullscreen_exit(true, mask_on) {
                FullscreenExit::ToggleOff => {
                    if let Err(error) = entry.window.update(cx, |_, window, _| {
                        window.toggle_fullscreen();
                    }) {
                        log::error!("failed to leave night mode full screen: {error:#}");
                    }
                }
                FullscreenExit::WaitUntilMaskOn => {
                    still_waiting.push(RequestedFullscreen {
                        window: entry.window,
                        exit_when_mask_on: true,
                    });
                }
                FullscreenExit::Leave => {}
            }
        }
        cx.global_mut::<NightMode>().fullscreen_windows = still_waiting;
        watch_pending_fullscreen(cx);
    }
}

fn watch_pending_fullscreen(cx: &mut App) {
    let pending: Vec<AnyWindowHandle> = cx
        .try_global::<NightMode>()
        .map(|mode| {
            mode.fullscreen_windows
                .iter()
                .filter(|entry| entry.exit_when_mask_on)
                .map(|entry| entry.window)
                .collect()
        })
        .unwrap_or_default();
    for window in pending {
        if let Err(error) = window.update(cx, |_, window, cx| {
            let handle = window.window_handle();
            let deadline = cx.background_executor().now() + Duration::from_secs(5);
            window.on_next_frame(move |window, cx| {
                settle_fullscreen_exit(handle, deadline, window, cx)
            });
        }) {
            log::error!("failed to watch night mode full screen: {error:#}");
        }
    }
}

fn settle_fullscreen_exit(
    handle: AnyWindowHandle,
    deadline: Instant,
    window: &mut Window,
    cx: &mut App,
) {
    let waiting = cx.try_global::<NightMode>().is_some_and(|mode| {
        mode.fullscreen_windows
            .iter()
            .any(|entry| entry.window == handle && entry.exit_when_mask_on)
    });
    if !waiting {
        return;
    }
    if window.is_fullscreen() || cx.background_executor().now() >= deadline {
        if window.is_fullscreen() {
            window.toggle_fullscreen();
        } else {
            log::warn!("Timed out waiting for night mode fullscreen");
        }
        cx.global_mut::<NightMode>()
            .fullscreen_windows
            .retain(|entry| entry.window != handle);
    } else {
        window
            .on_next_frame(move |window, cx| settle_fullscreen_exit(handle, deadline, window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{ParentElement, TestApp};
    use ui::FluentBuilder as _;

    fn sample(kind: NoticeKind) -> Notice {
        Notice {
            source: NoticeSource::Moon,
            kind,
            title: format!("{kind:?}").into(),
            body: None,
            actions: SmallVec::new(),
            dedupe_key: None,
            target: None,
            created_at: std::time::Instant::now(),
        }
    }

    #[test]
    fn enter_hides_chrome_and_escape_twice_restores_it() {
        let mut app = TestApp::new();
        app.update(|cx| {
            init(cx);
            assert!(!hides_chrome(cx));
            toggle(cx);
            assert!(is_active(cx));
            assert!(hides_chrome(cx));
            assert!(center_layout(cx));
            assert!(show_line_numbers(cx));
            assert!(handle_escape(cx));
            assert!(is_active(cx));
            assert!(escape_armed(cx));
            assert!(handle_escape(cx));
            assert!(!is_active(cx));
            assert!(!hides_chrome(cx));
        });
    }

    #[test]
    fn transition_is_400ms_in_240ms_out_and_120ms_when_reduced() {
        let enter = chrome_transition(true, false);
        assert_eq!(enter.duration, Duration::from_millis(400));
        assert!(enter.easing_tide);
        let exit = chrome_transition(false, false);
        assert_eq!(exit.duration, Duration::from_millis(240));
        assert!(exit.easing_tide);
        let reduced = chrome_transition(true, true);
        assert_eq!(reduced.duration, MoonDuration::REDUCED_CROSSFADE);
        assert!(!reduced.easing_tide);
    }

    #[test]
    fn dim_surroundings_turns_off_for_contrast_and_eclipse() {
        assert_eq!(
            dim_surroundings_opacity(true, true, false, false),
            Some(SURROUNDINGS_OPACITY)
        );
        assert_eq!(dim_surroundings_opacity(true, true, true, false), None);
        assert_eq!(dim_surroundings_opacity(true, true, false, true), None);
        assert_eq!(dim_surroundings_opacity(true, false, false, false), None);
        assert_eq!(dim_surroundings_opacity(false, true, false, false), None);
    }

    #[test]
    fn first_entry_posts_the_intro_and_later_entries_do_not() {
        let mut app = TestApp::new();
        app.update(|cx| {
            init(cx);
            toggle(cx);
            let hub = moon_notify::try_global_hub(cx).expect("intro hub");
            let titles: Vec<String> = hub
                .read(cx)
                .visible_notices()
                .iter()
                .map(|stored| stored.notice.title.to_string())
                .collect();
            assert!(titles.iter().any(|title| title == INTRO_COPY));
            toggle(cx);
            toggle(cx);
            let titles: Vec<String> = moon_notify::try_global_hub(cx)
                .expect("hub")
                .read(cx)
                .visible_notices()
                .iter()
                .map(|stored| stored.notice.title.to_string())
                .collect();
            assert_eq!(
                titles.iter().filter(|title| *title == INTRO_COPY).count(),
                1
            );
        });
    }

    #[test]
    fn night_mode_holds_ordinary_toasts_shows_errors_and_flushes_on_exit() {
        let mut app = TestApp::new();
        // A focused workspace window is what routes errors onto the toast stack.
        let mut window = app.open_window(|_window, _cx| gpui::EmptyView);
        window.update(|_view, window, _cx| {
            window.activate_window();
        });
        app.update(|cx| {
            init(cx);
            toggle(cx);
            let held = toast_stack::post_notice(cx, sample(NoticeKind::Info));
            assert_ne!(held.0 & HELD_BIT, 0);
            let needs_you = toast_stack::post_notice(cx, sample(NoticeKind::AgentNeedsYou));
            assert_ne!(needs_you.0 & HELD_BIT, 0);
            assert!(shows_satellite(cx));
            let error = toast_stack::post_notice(cx, sample(NoticeKind::Error));
            assert_eq!(error.0 & HELD_BIT, 0);
            let hub = moon_notify::try_global_hub(cx).expect("hub");
            assert!(hub.read(cx).is_visible(error));
            assert!(!hub.read(cx).visible_notices().iter().any(|stored| {
                stored.notice.kind == NoticeKind::Info && stored.notice.title.as_ref() != INTRO_COPY
            }));
            handle_escape(cx);
            handle_escape(cx);
            assert!(!is_active(cx));
            assert!(!shows_satellite(cx));
            let hub = moon_notify::try_global_hub(cx).expect("hub");
            assert!(hub.read(cx).visible_notices().iter().any(|stored| {
                stored.notice.kind == NoticeKind::Info && stored.notice.title.as_ref() != INTRO_COPY
            }));
        });
    }

    #[test]
    fn exit_waits_for_a_fullscreen_mask_that_is_not_on_yet() {
        assert_eq!(fullscreen_exit(true, true), FullscreenExit::ToggleOff);
        assert_eq!(
            fullscreen_exit(true, false),
            FullscreenExit::WaitUntilMaskOn
        );
        assert_eq!(fullscreen_exit(false, true), FullscreenExit::Leave);

        let mut mask_on = false;
        let mut requested = true;
        let mut toggles = 0;
        assert_eq!(
            fullscreen_exit(requested, mask_on),
            FullscreenExit::WaitUntilMaskOn
        );
        mask_on = true;
        assert_eq!(
            fullscreen_exit(requested, mask_on),
            FullscreenExit::ToggleOff
        );
        toggles += 1;
        mask_on = false;
        requested = false;
        assert_eq!(toggles, 1);
        assert!(!mask_on);
        assert_eq!(fullscreen_exit(requested, mask_on), FullscreenExit::Leave);
    }

    struct ChromeProbe;

    impl gpui::Render for ChromeProbe {
        fn render(
            &mut self,
            _window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            sync_chrome_fade(cx);
            div().when(chrome_is_fading(cx), |this| {
                this.child(chrome_fade_driver(cx))
            })
        }
    }

    #[test]
    fn reduce_motion_crossfades_chrome_linearly() {
        let mut app = TestApp::new();
        app.update(|cx| {
            init(cx);
            cx.set_reduce_motion(true);
        });
        let mut window = app.open_window(|_, _| ChromeProbe);
        window.update(|_, window, cx| {
            let _ = window.simulate_next_frame(cx);
        });
        app.update(|cx| toggle(cx));
        for entering in [true, false] {
            window.draw();
            app.advance_clock(Duration::from_millis(60));
            app.update(|cx| assert!((chrome_opacity(cx) - 0.5).abs() < 0.01));
            app.advance_clock(Duration::from_millis(60));
            window.draw();
            app.update(|cx| {
                assert_eq!(omits_chrome(cx), entering);
                assert!(!chrome_is_fading(cx));
                assert_eq!(chrome_opacity(cx), if entering { 0.0 } else { 1.0 });
                if entering {
                    toggle(cx);
                }
            });
        }
    }

    #[gpui::test]
    async fn second_escape_does_not_update_the_leased_workspace(cx: &mut gpui::TestAppContext) {
        use settings::Settings as _;

        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        let project = project::Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| crate::Workspace::test_new(project, window, cx));
        workspace.update_in(cx, |workspace, _window, cx| {
            AppState::set_global(workspace.app_state().clone(), cx);
            init(cx);
            toggle(cx);
            assert!(is_active(cx));
        });
        cx.executor().advance_clock(Duration::from_millis(400));
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(omits_chrome(cx));
            workspace.cancel(&menu::Cancel, window, cx);
            workspace.cancel(&menu::Cancel, window, cx);
            assert!(!is_active(cx));
            assert!(!hides_chrome(cx));
        });
        cx.executor().advance_clock(Duration::from_millis(240));
        workspace.update_in(cx, |workspace, window, cx| {
            assert_eq!(chrome_opacity(cx), 1.0);
            let show = TabBarSettings::get_global(cx).show;
            let pane = workspace.active_pane().clone();
            pane.update(cx, |pane, cx| {
                assert_eq!(pane.displays_tab_bar(window, cx), show);
            });
        });
    }

    #[test]
    fn hold_can_be_disabled() {
        let mut app = TestApp::new();
        app.update(|cx| {
            init(cx);
            let mut settings = NightModeSettings::default();
            settings.hold_notifications = false;
            set_settings(cx, settings);
            toggle(cx);
            let posted = toast_stack::post_notice(cx, sample(NoticeKind::Info));
            assert_eq!(posted.0 & HELD_BIT, 0);
        });
    }
}
