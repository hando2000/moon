use std::time::Duration;

use gpui::{AnyWindowHandle, App, Entity, Global};
use moon_actions::workspace::ToggleNightMode;
use moon_notify::{Notice, NoticeId, NoticeKind, NoticeSource, RouteContext};
use settings::Settings as _;
use smallvec::SmallVec;
use ui::MoonDuration;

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

struct NightMode {
    active: bool,
    escape_armed: bool,
    intro_shown: bool,
    settings: NightModeSettings,
    held: Vec<(NoticeId, Notice)>,
    next_held_id: u64,
    satellite: bool,
    fullscreen_windows: Vec<AnyWindowHandle>,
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
    sync_chrome(cx);
    if show_intro {
        toast_stack::post_notice_with_context(cx, intro_notice(cx), RouteContext::default());
    }
}

fn exit(cx: &mut App) {
    cx.global_mut::<NightMode>().active = false;
    cx.global_mut::<NightMode>().escape_armed = false;
    cx.global_mut::<NightMode>().satellite = false;
    sync_chrome(cx);
    let held = std::mem::take(&mut cx.global_mut::<NightMode>().held);
    for (_, notice) in held {
        toast_stack::post_notice(cx, notice);
    }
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
                        pane.set_should_display_tab_bar(|_, _| false);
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
        let already_fullscreen = cx
            .global::<NightMode>()
            .fullscreen_windows
            .contains(&window);
        if full_screen && !already_fullscreen {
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
                cx.global_mut::<NightMode>().fullscreen_windows.push(window);
            }
        }
    }

    if !active {
        let windows = std::mem::take(&mut cx.global_mut::<NightMode>().fullscreen_windows);
        for window in windows {
            if let Err(error) = window.update(cx, |_, window, _| {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
            }) {
                log::error!("failed to leave night mode full screen: {error:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestApp;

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
