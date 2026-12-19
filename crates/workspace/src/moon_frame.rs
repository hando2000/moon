use collections::{BTreeMap, HashMap};
use gpui::{
    Action as _, AnyElement, AnyView, App, AppContext as _, Bounds, Context, Entity, Global, Hsla,
    InteractiveElement as _, IntoElement, ParentElement, Pixels, Styled, Subscription, Task,
    Window, div, linear_color_stop, linear_gradient, px, relative,
};
use moon_actions::{
    moon_bar::{MoonBarMode, Toggle as ToggleMoonBar},
    theme::{CycleMoonTheme, SetMoonTheme},
};
use std::{cell::RefCell, rc::Rc, time::Duration};
use theme::{
    ActiveTheme, MOON_DAYMOON_THEME, MOON_ECLIPSE_THEME, MOON_NOCTURNE_THEME,
    MOON_NOCTURNE_TRANSLUCENT_THEME, Theme, ThemeRegistry, resolve_theme_name_alias,
};
use ui::{MoonDuration, MoonEasing};

use crate::{Workspace, dock::RESIZE_HANDLE_SIZE};

/// Canonical Moon workspace frame dimensions (design/07 §6).
pub const TITLE_BAR_HEIGHT: Pixels = px(40.0);
pub const MOON_BAR_TRIGGER_WIDTH: Pixels = px(520.0);
pub const MOON_BAR_TRIGGER_MIN_WIDTH: Pixels = px(240.0);
pub const MOON_BAR_TRIGGER_HEIGHT: Pixels = px(28.0);
pub const TAB_BAR_HEIGHT: Pixels = px(34.0);
pub const BREADCRUMB_HEIGHT: Pixels = px(26.0);
pub const STATUS_BAR_HEIGHT: Pixels = px(26.0);
pub const ACTIVITY_BAR_WIDTH: Pixels = px(44.0);
pub const ACTIVITY_BAR_SLOT_SIZE: Pixels = px(32.0);
pub const ACTIVITY_BAR_ICON_SIZE: Pixels = px(20.0);
pub const SIDEBAR_DEFAULT_WIDTH: Pixels = px(320.0);
pub const SIDEBAR_MIN_WIDTH: Pixels = px(260.0);
pub const SIDEBAR_MAX_WIDTH: Pixels = px(480.0);
pub const ORBIT_RAIL_WIDTH: Pixels = px(44.0);
pub const ORBIT_PANEL_DEFAULT_WIDTH: Pixels = px(400.0);
pub const ORBIT_PANEL_MIN_WIDTH: Pixels = px(320.0);
pub const ORBIT_PANEL_MAX_WIDTH: Pixels = px(640.0);
pub const BOTTOM_DOCK_DEFAULT_HEIGHT: Pixels = px(240.0);
pub const BOTTOM_DOCK_MIN_HEIGHT: Pixels = px(120.0);
pub const BOTTOM_DOCK_MAX_HEIGHT_RATIO: f32 = 0.60;
pub const EDITOR_MIN_WIDTH: Pixels = px(480.0);
pub const ORBIT_OVERLAY_EDITOR_THRESHOLD: Pixels = px(560.0);
pub const TOAST_WIDTH: Pixels = px(360.0);
pub const TOAST_MARGIN: Pixels = px(12.0);
const TERMINATOR_BAND_WIDTH: Pixels = px(64.0);

/// Computes the resting Moon Bar pill width inside a title bar of `title_bar_width`.
/// Target is 520px at reference sizes (1440x900, 1280x800), shrinking down to >= 240px.
pub fn moon_bar_trigger_width(title_bar_width: Pixels) -> Pixels {
    let available = (title_bar_width * 0.42).max(Pixels::ZERO);
    available.clamp(MOON_BAR_TRIGGER_MIN_WIDTH, MOON_BAR_TRIGGER_WIDTH)
}

/// Clamps the bottom dock height to 07 §6 bounds: min 120px, max 60% of workspace height.
pub fn clamp_bottom_dock_height(desired: Pixels, workspace_height: Pixels) -> Pixels {
    let max_from_bounds = (workspace_height - RESIZE_HANDLE_SIZE).max(Pixels::ZERO);
    let max_height = (workspace_height * BOTTOM_DOCK_MAX_HEIGHT_RATIO)
        .round()
        .min(max_from_bounds);
    let min_height = BOTTOM_DOCK_MIN_HEIGHT.min(max_height);
    desired.clamp(min_height, max_height)
}

/// Returns true when opening a right-side dock (such as Orbit) would leave the center editor
/// narrower than 560px (07 §6), so it should float as an e3 overlay instead of squeezing the editor.
pub fn should_right_dock_overlay(
    available_width: Pixels,
    left_dock_width: Pixels,
    right_dock_width: Pixels,
) -> bool {
    right_dock_width > Pixels::ZERO
        && available_width >= EDITOR_MIN_WIDTH
        && (available_width - left_dock_width - right_dock_width) < ORBIT_OVERLAY_EDITOR_THRESHOLD
}

// ---------------------------------------------------------------------------
// Toast anchor & overlay attachment points (03 §3.2, 07 §7, 07 §12 N3)
// ---------------------------------------------------------------------------

pub type ToastAnchor = Rc<dyn Fn(&Window, &App) -> Option<Bounds<Pixels>>>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToastPlacement {
    pub right_inset: Pixels,
    pub bottom_inset: Pixels,
    pub width: Pixels,
}

/// Computes the toast container placement inside the workspace bounds (above the status bar):
/// - Default (Orbit closed / no anchor): bottom-right, 12px above status bar and 12px left of right rail.
/// - Anchored (e.g. above Orbit composer): 12px above `anchor_bounds.top()`, right-aligned with the anchor
///   while staying at least 12px clear of any right edge rail.
pub fn compute_toast_placement(
    workspace_bounds: Bounds<Pixels>,
    right_rail_width: Pixels,
    anchor_bounds: Option<Bounds<Pixels>>,
) -> ToastPlacement {
    let min_right = right_rail_width.max(Pixels::ZERO) + TOAST_MARGIN;
    let Some(anchor) = anchor_bounds else {
        return ToastPlacement {
            right_inset: min_right,
            bottom_inset: TOAST_MARGIN,
            width: TOAST_WIDTH,
        };
    };

    let anchor_right_inset = (workspace_bounds.right() - anchor.right()).max(Pixels::ZERO);
    let right_inset = anchor_right_inset.max(min_right);
    let bottom_inset = (workspace_bounds.bottom() - anchor.top()).max(Pixels::ZERO) + TOAST_MARGIN;
    ToastPlacement {
        right_inset,
        bottom_inset,
        width: TOAST_WIDTH,
    }
}

pub struct ToastAnchorChanges;

#[derive(Default)]
struct ToastAnchorEntries {
    next_id: usize,
    anchors: BTreeMap<usize, ToastAnchor>,
}

struct ToastAnchorRegistry {
    changes: Entity<ToastAnchorChanges>,
    entries: Rc<RefCell<ToastAnchorEntries>>,
}

impl Global for ToastAnchorRegistry {}

pub fn ensure_toast_anchor_changes(cx: &mut App) -> Entity<ToastAnchorChanges> {
    if let Some(registry) = cx.try_global::<ToastAnchorRegistry>() {
        return registry.changes.clone();
    }
    let changes = cx.new(|_| ToastAnchorChanges);
    cx.set_global(ToastAnchorRegistry {
        changes: changes.clone(),
        entries: Rc::new(RefCell::new(ToastAnchorEntries::default())),
    });
    changes
}

pub fn notify_toast_anchors_changed(cx: &mut App) {
    if let Some(registry) = cx.try_global::<ToastAnchorRegistry>() {
        registry.changes.clone().update(cx, |_, cx| cx.notify());
    }
}

pub fn register_toast_anchor(
    cx: &mut App,
    anchor: impl Fn(&Window, &App) -> Option<Bounds<Pixels>> + 'static,
) -> Subscription {
    ensure_toast_anchor_changes(cx);
    let entries = cx.global::<ToastAnchorRegistry>().entries.clone();
    let id = {
        let mut guard = entries.borrow_mut();
        let id = guard.next_id;
        guard.next_id += 1;
        guard.anchors.insert(id, Rc::new(anchor));
        id
    };
    notify_toast_anchors_changed(cx);
    Subscription::new(move || {
        entries.borrow_mut().anchors.remove(&id);
    })
}

pub fn toast_anchors(cx: &App) -> Vec<ToastAnchor> {
    cx.try_global::<ToastAnchorRegistry>()
        .map(|registry| {
            registry
                .entries
                .borrow()
                .anchors
                .values()
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

pub fn resolve_toast_anchor(window: &Window, cx: &App) -> Option<Bounds<Pixels>> {
    let anchors = toast_anchors(cx);
    anchors
        .into_iter()
        .rev()
        .find_map(|anchor| anchor(window, cx))
}

pub type ToastOverlayFactory = Rc<dyn Fn(&mut Window, &mut App) -> AnyView>;

pub struct ToastOverlayChanges;

#[derive(Default)]
struct ToastOverlayEntries {
    next_id: usize,
    overlays: BTreeMap<usize, ToastOverlayFactory>,
}

struct ToastOverlayRegistry {
    changes: Entity<ToastOverlayChanges>,
    entries: Rc<RefCell<ToastOverlayEntries>>,
}

impl Global for ToastOverlayRegistry {}

pub fn ensure_toast_overlay_changes(cx: &mut App) -> Entity<ToastOverlayChanges> {
    if let Some(registry) = cx.try_global::<ToastOverlayRegistry>() {
        return registry.changes.clone();
    }
    let changes = cx.new(|_| ToastOverlayChanges);
    cx.set_global(ToastOverlayRegistry {
        changes: changes.clone(),
        entries: Rc::new(RefCell::new(ToastOverlayEntries::default())),
    });
    changes
}

pub fn notify_toast_overlay_changed(cx: &mut App) {
    if let Some(registry) = cx.try_global::<ToastOverlayRegistry>() {
        registry.changes.clone().update(cx, |_, cx| cx.notify());
    }
}

/// Registers a workspace toast stack view (used by G24) mounted at [`compute_toast_placement`].
pub fn register_toast_overlay(
    cx: &mut App,
    build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
) -> Subscription {
    ensure_toast_overlay_changes(cx);
    let entries = cx.global::<ToastOverlayRegistry>().entries.clone();
    let id = {
        let mut guard = entries.borrow_mut();
        let id = guard.next_id;
        guard.next_id += 1;
        guard.overlays.insert(id, Rc::new(build));
        id
    };
    notify_toast_overlay_changed(cx);
    Subscription::new(move || {
        entries.borrow_mut().overlays.remove(&id);
    })
}

fn toast_overlay_entries(cx: &App) -> Vec<(usize, ToastOverlayFactory)> {
    cx.try_global::<ToastOverlayRegistry>()
        .map(|registry| {
            registry
                .entries
                .borrow()
                .overlays
                .iter()
                .map(|(&id, factory)| (id, factory.clone()))
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Default)]
pub(crate) struct ToastOverlayHost {
    views: HashMap<usize, AnyView>,
}

impl ToastOverlayHost {
    pub(crate) fn render(
        &mut self,
        placement: ToastPlacement,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let entries = toast_overlay_entries(cx);
        let active_ids: Vec<usize> = entries.iter().map(|(id, _)| *id).collect();
        self.views.retain(|id, _| active_ids.contains(id));

        let (id, factory) = entries.into_iter().last()?;
        let view = self
            .views
            .entry(id)
            .or_insert_with(|| factory(window, cx))
            .clone();
        Some(
            div()
                .id("moon-toast-overlay-anchor")
                .absolute()
                .right(placement.right_inset)
                .bottom(placement.bottom_inset)
                .w(placement.width)
                .child(view)
                .into_any_element(),
        )
    }
}

// ---------------------------------------------------------------------------
// Moon Bar attachment points (title bar trigger + Toggle action fallback)
// ---------------------------------------------------------------------------

pub type MoonBarTriggerFactory = Rc<dyn Fn(&mut Window, &mut App) -> AnyView>;
pub type MoonBarToggleHandler =
    Rc<dyn Fn(&ToggleMoonBar, &mut Workspace, &mut Window, &mut Context<Workspace>)>;

pub struct MoonBarTriggerChanges;

#[derive(Default)]
struct MoonBarEntries {
    next_id: usize,
    triggers: BTreeMap<usize, MoonBarTriggerFactory>,
    handlers: BTreeMap<usize, MoonBarToggleHandler>,
}

struct MoonBarRegistry {
    changes: Entity<MoonBarTriggerChanges>,
    entries: Rc<RefCell<MoonBarEntries>>,
}

impl Global for MoonBarRegistry {}

pub fn ensure_moon_bar_trigger_changes(cx: &mut App) -> Entity<MoonBarTriggerChanges> {
    if let Some(registry) = cx.try_global::<MoonBarRegistry>() {
        return registry.changes.clone();
    }
    let changes = cx.new(|_| MoonBarTriggerChanges);
    cx.set_global(MoonBarRegistry {
        changes: changes.clone(),
        entries: Rc::new(RefCell::new(MoonBarEntries::default())),
    });
    changes
}

pub fn notify_moon_bar_trigger_changed(cx: &mut App) {
    if let Some(registry) = cx.try_global::<MoonBarRegistry>() {
        registry.changes.clone().update(cx, |_, cx| cx.notify());
    }
}

/// Registers a custom resting Moon Bar trigger view to mount centered inside the title bar.
pub fn register_moon_bar_trigger(
    cx: &mut App,
    build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
) -> Subscription {
    ensure_moon_bar_trigger_changes(cx);
    let entries = cx.global::<MoonBarRegistry>().entries.clone();
    let id = {
        let mut guard = entries.borrow_mut();
        let id = guard.next_id;
        guard.next_id += 1;
        guard.triggers.insert(id, Rc::new(build));
        id
    };
    notify_moon_bar_trigger_changed(cx);
    Subscription::new(move || {
        entries.borrow_mut().triggers.remove(&id);
    })
}

pub fn moon_bar_trigger_factory(cx: &App) -> Option<(usize, MoonBarTriggerFactory)> {
    cx.try_global::<MoonBarRegistry>()?
        .entries
        .borrow()
        .triggers
        .iter()
        .next_back()
        .map(|(&id, factory)| (id, factory.clone()))
}

/// Registers the workspace handler for `moon_actions::moon_bar::Toggle` (used by `plugin_moon_bar`).
pub fn register_moon_bar_handler(
    cx: &mut App,
    handler: impl Fn(&ToggleMoonBar, &mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Subscription {
    ensure_moon_bar_trigger_changes(cx);
    let entries = cx.global::<MoonBarRegistry>().entries.clone();
    let id = {
        let mut guard = entries.borrow_mut();
        let id = guard.next_id;
        guard.next_id += 1;
        guard.handlers.insert(id, Rc::new(handler));
        id
    };
    Subscription::new(move || {
        entries.borrow_mut().handlers.remove(&id);
    })
}

pub(crate) fn toggle_moon_bar(
    workspace: &mut Workspace,
    action: &ToggleMoonBar,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let handler = cx.try_global::<MoonBarRegistry>().and_then(|registry| {
        registry
            .entries
            .borrow()
            .handlers
            .values()
            .next_back()
            .cloned()
    });
    if let Some(handler) = handler {
        handler(action, workspace, window, cx);
        return;
    }

    // Fallback before plugin_moon_bar (G37) is active so clicking the resting pill or dispatching
    // moon_bar::Toggle continues to open the matching built-in picker.
    let fallback_action: Box<dyn gpui::Action> = match action.mode {
        Some(MoonBarMode::Commands) => moon_actions::command_palette::Toggle.boxed_clone(),
        _ => crate::ToggleFileFinder::default().boxed_clone(),
    };
    window.dispatch_action(fallback_action, cx);
}

// ---------------------------------------------------------------------------
// Theme cycling & Phase sweep (07 §4, 07 §5)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhaseSweepMode {
    /// 400ms left-to-right terminator sweep using `ease.tide`.
    Sweep,
    /// 120ms flat crossfade when Reduce Motion is enabled.
    ReducedCrossfade,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PhaseSweepFrame {
    Sweep {
        /// Eased sweep position in `0.0..=1.0` (left -> right).
        progress: f32,
        /// Opacity of the receding previous-theme veil on the right side of the terminator.
        veil_opacity: f32,
        from_bg: Hsla,
        terminator_light: Hsla,
        terminator_dark: Hsla,
    },
    Crossfade {
        /// Remaining opacity of the previous-theme veil (`1.0 -> 0.0`).
        opacity: f32,
        from_bg: Hsla,
    },
}

pub(crate) struct PhaseSweep {
    pub(crate) id: u64,
    started_at: std::time::Instant,
    duration: Duration,
    mode: PhaseSweepMode,
    from_bg: Hsla,
    terminator_light: Hsla,
    terminator_dark: Hsla,
    _finish_task: Task<()>,
}

impl PhaseSweep {
    pub(crate) fn start(
        id: u64,
        from_bg: Hsla,
        target_theme: &Theme,
        reduce_motion: bool,
        workspace: gpui::WeakEntity<Workspace>,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let (mode, duration) = if reduce_motion {
            (
                PhaseSweepMode::ReducedCrossfade,
                MoonDuration::REDUCED_CROSSFADE,
            )
        } else {
            (PhaseSweepMode::Sweep, MoonDuration::SLOW)
        };
        let started_at = cx.background_executor().now();
        let finish_task = cx.spawn(async move |_, cx| {
            cx.background_executor().timer(duration).await;
            workspace
                .update(cx, |workspace, cx| {
                    if workspace
                        .phase_sweep
                        .as_ref()
                        .is_some_and(|sweep| sweep.id == id)
                    {
                        workspace.phase_sweep = None;
                        cx.notify();
                    }
                })
                .ok();
        });

        let moon = target_theme.moon();
        Self {
            id,
            started_at,
            duration,
            mode,
            from_bg,
            terminator_light: moon.terminator_light,
            terminator_dark: moon.terminator_dark,
            _finish_task: finish_task,
        }
    }

    #[cfg(test)]
    pub fn mode(&self) -> PhaseSweepMode {
        self.mode
    }

    #[cfg(test)]
    pub fn duration(&self) -> Duration {
        self.duration
    }

    pub fn sample(&self, now: std::time::Instant) -> Option<PhaseSweepFrame> {
        let elapsed = now.saturating_duration_since(self.started_at);
        if elapsed >= self.duration || self.duration.is_zero() {
            return None;
        }
        let raw_t = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        match self.mode {
            PhaseSweepMode::Sweep => {
                let progress = MoonEasing::Tide.curve()(raw_t).clamp(0.0, 1.0);
                // Fade out smoothly near the right edge so the veil dissolves cleanly at 100%.
                let veil_opacity = (1.0_f32 - progress.powf(1.6)).clamp(0.0, 1.0) * 0.92;
                Some(PhaseSweepFrame::Sweep {
                    progress,
                    veil_opacity,
                    from_bg: self.from_bg,
                    terminator_light: self.terminator_light,
                    terminator_dark: self.terminator_dark,
                })
            }
            PhaseSweepMode::ReducedCrossfade => {
                let opacity = (1.0 - raw_t).clamp(0.0, 1.0);
                Some(PhaseSweepFrame::Crossfade {
                    opacity,
                    from_bg: self.from_bg,
                })
            }
        }
    }

    pub(crate) fn render(&self, window: &mut Window, cx: &App) -> Option<AnyElement> {
        let now = cx.background_executor().now();
        let frame = self.sample(now)?;
        window.request_animation_frame();

        match frame {
            PhaseSweepFrame::Crossfade { opacity, from_bg } => Some(
                div()
                    .id(("phase-sweep-crossfade", self.id))
                    .absolute()
                    .inset_0()
                    .bg(from_bg.opacity(opacity))
                    .into_any_element(),
            ),
            PhaseSweepFrame::Sweep {
                progress,
                veil_opacity,
                from_bg,
                terminator_light,
                terminator_dark,
            } => {
                let remaining = (1.0 - progress).max(0.0);
                let edge_opacity = (1.0 - (progress * 2.0 - 1.0).abs().powf(2.0)).clamp(0.2, 1.0);
                let terminator_gradient = linear_gradient(
                    90.0,
                    linear_color_stop(terminator_dark.opacity(0.0), 0.0),
                    linear_color_stop(terminator_light.opacity(edge_opacity * 0.85), 1.0),
                );

                Some(
                    div()
                        .id(("phase-sweep-overlay", self.id))
                        .absolute()
                        .inset_0()
                        .overflow_hidden()
                        // Receding previous-theme veil covering the unswept right side.
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(relative(progress))
                                .w(relative(remaining))
                                .bg(from_bg.opacity(veil_opacity)),
                        )
                        // Luminous terminator band sweeping left -> right along the phase boundary.
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(relative(progress))
                                .ml(-TERMINATOR_BAND_WIDTH)
                                .w(TERMINATOR_BAND_WIDTH)
                                .bg(terminator_gradient),
                        )
                        .into_any_element(),
                )
            }
        }
    }
}

/// Returns the next Moon theme in the canonical `Nocturne -> Daymoon -> Eclipse -> Nocturne` cycle.
pub fn next_moon_theme_name(current_theme_name: &str) -> &'static str {
    match resolve_theme_name_alias(current_theme_name) {
        MOON_NOCTURNE_THEME | MOON_NOCTURNE_TRANSLUCENT_THEME => MOON_DAYMOON_THEME,
        MOON_DAYMOON_THEME => MOON_ECLIPSE_THEME,
        MOON_ECLIPSE_THEME => MOON_NOCTURNE_THEME,
        _ => MOON_NOCTURNE_THEME,
    }
}

pub(crate) fn cycle_moon_theme(
    workspace: &mut Workspace,
    _: &CycleMoonTheme,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let from_bg = cx.theme().colors().background;
    let next_theme = next_moon_theme_name(cx.theme().name.as_ref());
    if let Ok(target_theme) = ThemeRegistry::global(cx).get(next_theme) {
        workspace.start_phase_sweep(from_bg, &target_theme, cx);
    }
    let fs = workspace.project().read(cx).fs().clone();
    settings::update_settings_file(fs, cx, move |settings, _cx| {
        settings.theme.theme = Some(settings::ThemeSelection::Static(settings::ThemeName(
            next_theme.into(),
        )));
    });
}

pub(crate) fn set_moon_theme(
    workspace: &mut Workspace,
    action: &SetMoonTheme,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let resolved = resolve_theme_name_alias(&action.name);
    let Ok(target_theme) = ThemeRegistry::global(cx).get(resolved) else {
        log::warn!("moon theme not found: {}", action.name);
        return;
    };
    if cx.theme().name.as_ref() != target_theme.name.as_ref() {
        let from_bg = cx.theme().colors().background;
        workspace.start_phase_sweep(from_bg, &target_theme, cx);
    }
    let canonical_name: std::sync::Arc<str> = target_theme.name.as_ref().into();
    let fs = workspace.project().read(cx).fs().clone();
    settings::update_settings_file(fs, cx, move |settings, _cx| {
        settings.theme.theme = Some(settings::ThemeSelection::Static(settings::ThemeName(
            canonical_name,
        )));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_test;
    use fs::FakeFs;
    use gpui::{TestAppContext, point, size};
    use project::Project;
    use serde_json::json;
    use settings::{SettingsStore, ThemeName, ThemeSelection};
    use std::{sync::Arc, time::Duration};
    use util::path;

    #[test]
    fn canonical_frame_dimensions_and_layout_helpers_match_07() {
        assert_eq!(TITLE_BAR_HEIGHT, px(40.0));
        assert_eq!(MOON_BAR_TRIGGER_WIDTH, px(520.0));
        assert_eq!(MOON_BAR_TRIGGER_MIN_WIDTH, px(240.0));
        assert_eq!(MOON_BAR_TRIGGER_HEIGHT, px(28.0));
        assert_eq!(TAB_BAR_HEIGHT, px(34.0));
        assert_eq!(BREADCRUMB_HEIGHT, px(26.0));
        assert_eq!(STATUS_BAR_HEIGHT, px(26.0));
        assert_eq!(ACTIVITY_BAR_WIDTH, px(44.0));
        assert_eq!(ACTIVITY_BAR_SLOT_SIZE, px(32.0));
        assert_eq!(ACTIVITY_BAR_ICON_SIZE, px(20.0));
        assert_eq!(SIDEBAR_DEFAULT_WIDTH, px(320.0));
        assert_eq!(SIDEBAR_MIN_WIDTH, px(260.0));
        assert_eq!(SIDEBAR_MAX_WIDTH, px(480.0));
        assert_eq!(ORBIT_RAIL_WIDTH, px(44.0));
        assert_eq!(ORBIT_PANEL_DEFAULT_WIDTH, px(400.0));
        assert_eq!(BOTTOM_DOCK_DEFAULT_HEIGHT, px(240.0));
        assert_eq!(BOTTOM_DOCK_MIN_HEIGHT, px(120.0));
        assert_eq!(EDITOR_MIN_WIDTH, px(480.0));
        assert_eq!(ORBIT_OVERLAY_EDITOR_THRESHOLD, px(560.0));

        // Moon Bar resting width at 1440, 1280, and narrow windows.
        assert_eq!(moon_bar_trigger_width(px(1440.0)), px(520.0));
        assert_eq!(moon_bar_trigger_width(px(1280.0)), px(520.0));
        assert!(moon_bar_trigger_width(px(800.0)) >= px(240.0));
        assert_eq!(moon_bar_trigger_width(px(400.0)), px(240.0));

        // Bottom dock clamping (min 120px, max 60% height).
        assert_eq!(clamp_bottom_dock_height(px(80.0), px(800.0)), px(120.0));
        assert_eq!(clamp_bottom_dock_height(px(240.0), px(800.0)), px(240.0));
        assert_eq!(clamp_bottom_dock_height(px(600.0), px(800.0)), px(480.0));

        // Orbit overlay switches on when remaining editor width drops below 560px.
        // At 1440 (minus 44 activity + 44 rail = 1352): 1352 - 320 - 400 = 632 >= 560 -> docked.
        assert!(!should_right_dock_overlay(
            px(1352.0),
            SIDEBAR_DEFAULT_WIDTH,
            ORBIT_PANEL_DEFAULT_WIDTH
        ));
        // At 1280 (minus 44 activity + 44 rail = 1192): 1192 - 320 - 400 = 472 < 560 -> overlay e3.
        assert!(should_right_dock_overlay(
            px(1192.0),
            SIDEBAR_DEFAULT_WIDTH,
            ORBIT_PANEL_DEFAULT_WIDTH
        ));
    }

    #[test]
    fn compute_toast_placement_respects_rail_and_orbit_composer_anchor() {
        let workspace_bounds = Bounds {
            origin: point(px(0.0), px(40.0)),
            size: size(px(1440.0), px(834.0)),
        };

        // Orbit closed, no rail: 12px from right edge, 12px above status bar.
        let closed = compute_toast_placement(workspace_bounds, Pixels::ZERO, None);
        assert_eq!(closed.right_inset, px(12.0));
        assert_eq!(closed.bottom_inset, px(12.0));
        assert_eq!(closed.width, px(360.0));

        // Orbit rail (44px) visible, no composer anchor: 44 + 12 = 56px from right edge.
        let with_rail = compute_toast_placement(workspace_bounds, px(44.0), None);
        assert_eq!(with_rail.right_inset, px(56.0));
        assert_eq!(with_rail.bottom_inset, px(12.0));

        // Orbit open with composer at bottom-right (top = 740, right = 1396, bottom = 874).
        let composer = Bounds {
            origin: point(px(996.0), px(740.0)),
            size: size(px(400.0), px(134.0)),
        };
        let anchored = compute_toast_placement(workspace_bounds, px(44.0), Some(composer));
        // bottom of workspace = 40 + 834 = 874 -> 874 - 740 + 12 = 146px above workspace bottom.
        assert_eq!(anchored.bottom_inset, px(146.0));
        assert_eq!(anchored.right_inset, px(56.0));
    }

    #[test]
    fn next_moon_theme_name_cycles_nocturne_daymoon_eclipse() {
        assert_eq!(next_moon_theme_name("Moon Nocturne"), "Moon Daymoon");
        assert_eq!(
            next_moon_theme_name("Moon Nocturne Translucent"),
            "Moon Daymoon"
        );
        assert_eq!(next_moon_theme_name("Moon Daymoon"), "Moon Eclipse");
        assert_eq!(next_moon_theme_name("Moon Eclipse"), "Moon Nocturne");

        assert_eq!(next_moon_theme_name("Moon Dark"), "Moon Daymoon");
        assert_eq!(next_moon_theme_name("Moon Light"), "Moon Eclipse");
        assert_eq!(
            next_moon_theme_name("Moon Dark Translucent"),
            "Moon Daymoon"
        );

        assert_eq!(next_moon_theme_name("One Dark"), "Moon Nocturne");
    }

    #[gpui::test]
    async fn test_phase_sweep_runs_400ms_tide_and_clears(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            theme_settings::load_user_theme(
                &ThemeRegistry::global(cx),
                include_bytes!("../../../assets/themes/moon/moon.json"),
            )
            .unwrap();
            cx.set_reduce_motion(false);
        });

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/root"), json!({ "file.rs": "fn main() {}\n" }))
            .await;
        let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        workspace.update_in(cx, |workspace, window, cx| {
            // Eclipse is never the default initial Light/Dark theme, so switching to it always
            // produces a genuine theme change regardless of test window appearance.
            assert_ne!(cx.theme().name.as_ref(), MOON_ECLIPSE_THEME);
            set_moon_theme(
                workspace,
                &SetMoonTheme {
                    name: MOON_ECLIPSE_THEME.to_string(),
                },
                window,
                cx,
            );
        });

        // Immediately active in Sweep mode (400ms).
        workspace.read_with(cx, |workspace, cx| {
            let sweep = workspace
                .phase_sweep
                .as_ref()
                .expect("phase sweep should be active");
            assert_eq!(sweep.mode(), PhaseSweepMode::Sweep);
            assert_eq!(sweep.duration(), Duration::from_millis(400));
            let frame = sweep
                .sample(cx.background_executor().now())
                .expect("initial sweep frame");
            assert!(matches!(frame, PhaseSweepFrame::Sweep { progress, .. } if progress <= 0.01));
        });

        // Halfway through (200ms): progress should be around midpoint (~0.5 for Tide easing).
        cx.executor().advance_clock(Duration::from_millis(200));
        workspace.read_with(cx, |workspace, cx| {
            let sweep = workspace
                .phase_sweep
                .as_ref()
                .expect("phase sweep still running at 200ms");
            let frame = sweep
                .sample(cx.background_executor().now())
                .expect("midpoint sweep frame");
            match frame {
                PhaseSweepFrame::Sweep { progress, .. } => {
                    assert!(
                        progress > 0.35 && progress < 0.65,
                        "expected mid-sweep progress, got {progress}"
                    );
                }
                other => panic!("expected Sweep frame, got {other:?}"),
            }
        });

        // After 400ms: sweep completes and clears itself.
        cx.executor().advance_clock(Duration::from_millis(210));
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, _| {
            assert!(workspace.phase_sweep.is_none());
        });
    }

    #[gpui::test]
    async fn test_phase_sweep_uses_120ms_crossfade_when_reduce_motion_enabled(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        cx.update(|cx| {
            theme_settings::load_user_theme(
                &ThemeRegistry::global(cx),
                include_bytes!("../../../assets/themes/moon/moon.json"),
            )
            .unwrap();
            cx.set_reduce_motion(true);
        });

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/root"), json!({ "file.rs": "fn main() {}\n" }))
            .await;
        let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        workspace.update_in(cx, |workspace, window, cx| {
            cycle_moon_theme(workspace, &CycleMoonTheme, window, cx);
        });

        workspace.read_with(cx, |workspace, cx| {
            let sweep = workspace
                .phase_sweep
                .as_ref()
                .expect("reduced crossfade should be active");
            assert_eq!(sweep.mode(), PhaseSweepMode::ReducedCrossfade);
            assert_eq!(sweep.duration(), Duration::from_millis(120));
            let frame = sweep
                .sample(cx.background_executor().now())
                .expect("initial crossfade frame");
            assert!(matches!(frame, PhaseSweepFrame::Crossfade { opacity, .. } if opacity >= 0.99));
        });

        // At 60ms: ~50% opacity crossfade, no spatial sweep.
        cx.executor().advance_clock(Duration::from_millis(60));
        workspace.read_with(cx, |workspace, cx| {
            let sweep = workspace
                .phase_sweep
                .as_ref()
                .expect("crossfade still active at 60ms");
            let frame = sweep
                .sample(cx.background_executor().now())
                .expect("mid crossfade frame");
            match frame {
                PhaseSweepFrame::Crossfade { opacity, .. } => {
                    assert!(
                        (opacity - 0.5).abs() < 0.05,
                        "expected ~0.5 opacity at 60ms, got {opacity}"
                    );
                }
                other => panic!("expected Crossfade frame, got {other:?}"),
            }
        });

        // After 120ms: clears cleanly.
        cx.executor().advance_clock(Duration::from_millis(70));
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, _| {
            assert!(workspace.phase_sweep.is_none());
        });
    }

    #[gpui::test]
    async fn test_moon_bar_handler_registration_and_unwind(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        let received = Rc::new(RefCell::new(Vec::<Option<MoonBarMode>>::new()));
        let subscription = cx.update(|_, cx| {
            let received = received.clone();
            register_moon_bar_handler(cx, move |action, _, _, _| {
                received.borrow_mut().push(action.mode.clone());
            })
        });

        workspace.update_in(cx, |workspace, window, cx| {
            toggle_moon_bar(
                workspace,
                &ToggleMoonBar {
                    mode: Some(MoonBarMode::Ask),
                },
                window,
                cx,
            );
        });
        assert_eq!(*received.borrow(), vec![Some(MoonBarMode::Ask)]);

        drop(subscription);
        workspace.update_in(cx, |workspace, window, cx| {
            toggle_moon_bar(workspace, &ToggleMoonBar { mode: None }, window, cx);
        });
        // Dropping the handler stops routing to it.
        assert_eq!(*received.borrow(), vec![Some(MoonBarMode::Ask)]);
    }

    #[gpui::test]
    async fn test_cycle_moon_theme_cycles_nocturne_daymoon_eclipse_and_persists(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        cx.update(|cx| {
            theme_settings::load_user_theme(
                &ThemeRegistry::global(cx),
                include_bytes!("../../../assets/themes/moon/moon.json"),
            )
            .unwrap();
        });

        let fs = FakeFs::new(cx.executor());
        let settings_fs: Arc<dyn fs::Fs> = fs.clone();
        fs.insert_tree(path!("/root"), json!({ "file.rs": "fn main() {}\n" }))
            .await;

        let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        workspace.update_in(cx, |_workspace, _window, cx| {
            settings::update_settings_file(settings_fs.clone(), cx, |settings, _cx| {
                settings.theme.theme = Some(ThemeSelection::Static(ThemeName(
                    MOON_NOCTURNE_THEME.into(),
                )));
            });
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), MOON_NOCTURNE_THEME));

        for expected in [MOON_DAYMOON_THEME, MOON_ECLIPSE_THEME, MOON_NOCTURNE_THEME] {
            workspace.update_in(cx, |workspace, window, cx| {
                cycle_moon_theme(workspace, &CycleMoonTheme, window, cx);
            });
            cx.executor().advance_clock(Duration::from_millis(200));
            cx.run_until_parked();

            cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), expected));
            let settings_text = SettingsStore::load_settings(&settings_fs).await.unwrap();
            let parsed: serde_json::Value =
                settings::parse_json_with_comments(&settings_text).unwrap();
            assert_eq!(parsed["theme"], json!(expected));
        }
    }

    #[gpui::test]
    async fn test_set_moon_theme_supports_canonical_and_legacy_aliases(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            theme_settings::load_user_theme(
                &ThemeRegistry::global(cx),
                include_bytes!("../../../assets/themes/moon/moon.json"),
            )
            .unwrap();
        });

        let fs = FakeFs::new(cx.executor());
        let settings_fs: Arc<dyn fs::Fs> = fs.clone();
        fs.insert_tree(path!("/root"), json!({ "file.rs": "fn main() {}\n" }))
            .await;

        let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        workspace.update_in(cx, |workspace, window, cx| {
            set_moon_theme(
                workspace,
                &SetMoonTheme {
                    name: "Moon Light".to_string(),
                },
                window,
                cx,
            );
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), MOON_DAYMOON_THEME));

        workspace.update_in(cx, |workspace, window, cx| {
            set_moon_theme(
                workspace,
                &SetMoonTheme {
                    name: MOON_ECLIPSE_THEME.to_string(),
                },
                window,
                cx,
            );
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), MOON_ECLIPSE_THEME));

        workspace.update_in(cx, |workspace, window, cx| {
            set_moon_theme(
                workspace,
                &SetMoonTheme {
                    name: "Nonexistent Theme".to_string(),
                },
                window,
                cx,
            );
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), MOON_ECLIPSE_THEME));
        let settings_text = SettingsStore::load_settings(&settings_fs).await.unwrap();
        let parsed: serde_json::Value = settings::parse_json_with_comments(&settings_text).unwrap();
        assert_eq!(parsed["theme"], json!(MOON_ECLIPSE_THEME));
    }

    #[test]
    fn default_macos_keymap_binds_alt_cmd_t_globally_to_cycle_moon_theme() {
        let keymap: Vec<serde_json::Value> = settings::parse_json_with_comments(include_str!(
            "../../../assets/keymaps/default-macos.json"
        ))
        .unwrap();

        let global_block = keymap
            .iter()
            .find(|entry| entry.get("context").is_none())
            .expect("missing global keymap block");
        assert_eq!(
            global_block["bindings"]["alt-cmd-t"],
            json!("theme::CycleMoonTheme")
        );

        let pane_blocks = keymap
            .iter()
            .filter(|entry| entry.get("context").and_then(|c| c.as_str()) == Some("Pane"));
        for pane in pane_blocks {
            assert!(
                pane["bindings"].get("alt-cmd-t").is_none(),
                "Pane context must not shadow global alt-cmd-t"
            );
        }
    }
}
