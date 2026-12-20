//! Pure Orbit rail and header scenes (Orbit and AgentAvatar cards). They take plain data so the
//! live rail, the live panel header and the visual goldens all draw the same elements.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, BoxShadow, ElementId, FontWeight, Hsla, IntoElement, ParentElement,
    PathBuilder, Pixels, RenderOnce, Role, SharedString, Window, canvas, div, point, px,
};
use theme::ActiveTheme as _;
use ui::{
    IconName, LoopBudget, LoopKind, LoopLease, MoonDuration, MoonEasing, StatusGlyph,
    StatusGlyphKind, Tooltip, prelude::*,
};

/// Orbit rail width (07 §6).
pub const RAIL_WIDTH_PX: f32 = 44.0;
/// Orbit panel header height (C.9.1).
pub const HEADER_HEIGHT_PX: f32 = 44.0;
/// Session title strip under the header.
pub const SESSION_STRIP_HEIGHT_PX: f32 = 32.0;
/// Avatar disc on the rail (C.5.6).
pub const RAIL_AVATAR_PX: f32 = 28.0;
/// Avatar disc in the panel header (C.9.1).
pub const HEADER_AVATAR_PX: f32 = 20.0;
/// Avatars shown before the overflow item (C.5.6).
pub const MAX_RAIL_AVATARS: usize = 8;
/// Default Orbit panel width (07 §6).
pub const PANEL_WIDTH_PX: f32 = 400.0;
/// Minimum Orbit panel width.
pub const PANEL_MIN_PX: f32 = 320.0;
/// Below this editor width the panel overlays the editor instead of squeezing it.
pub const EDITOR_MIN_PX: f32 = 560.0;

const RAIL_GAP_PX: f32 = 14.0;
const RAIL_PADDING_PX: f32 = 12.0;
const ORBIT_OFFSET_PX: f32 = 4.0;
const SATELLITE_PX: f32 = 6.0;
const NEEDS_YOU_DOT_PX: f32 = 9.0;
const USAGE_RING_PX: f32 = 16.0;
/// The card breathes the "Needs you" dot every 2s; the motion scale has no 2s step, so this is
/// five `SLOW` steps.
const NEEDS_YOU_BREATH: Duration = MoonDuration::SLOW.saturating_mul(5);

/// What one provider's avatar says. Each state has its own shape, so colour is never the only
/// signal (Harvest and warning are 2.8 ΔE apart for deuteranopes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OrbitAvatarState {
    Idle,
    /// The provider cannot run here: offline, restricted or not installed.
    Unavailable,
    Done,
    Running,
    NeedsSignIn,
    Error,
    NeedsYou,
}

impl OrbitAvatarState {
    /// Needs you > error > needs sign-in > running > done > unavailable > idle.
    pub fn urgency(self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Unavailable => 1,
            Self::Done => 2,
            Self::Running => 3,
            Self::NeedsSignIn => 4,
            Self::Error => 5,
            Self::NeedsYou => 6,
        }
    }

    pub fn accessible_label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Unavailable => "unavailable",
            Self::Done => "done",
            Self::Running => "working",
            Self::NeedsSignIn => "needs sign-in",
            Self::Error => "error",
            Self::NeedsYou => "needs your decision",
        }
    }

    /// The short visible label the card pairs with the shape.
    pub fn visible_label(self) -> Option<&'static str> {
        match self {
            Self::NeedsYou => Some("Needs you"),
            Self::NeedsSignIn => Some("Sign in"),
            _ => None,
        }
    }
}

/// "Claude Code, working", "Codex, needs your decision".
pub fn avatar_accessible_label(name: &str, state: OrbitAvatarState) -> String {
    format!("{name}, {}", state.accessible_label())
}

/// "+3" for three providers past the eighth avatar.
pub fn overflow_label(hidden: usize) -> String {
    format!("+{hidden}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelPlacement {
    Docked,
    Overlay,
}

/// Whether the panel docks beside the editor or floats over it. `other_chrome_width` is
/// everything else beside the editor: sidebar, activity bars and edge rails.
pub fn panel_placement(
    workspace_width: f32,
    other_chrome_width: f32,
    panel_width: f32,
) -> PanelPlacement {
    let editor_width = workspace_width - other_chrome_width - panel_width;
    if editor_width < EDITOR_MIN_PX {
        PanelPlacement::Overlay
    } else {
        PanelPlacement::Docked
    }
}

/// The width the panel asks the dock for before the user resizes it. The dock cannot float a
/// panel, so where the design overlays, the panel takes its minimum to squeeze the editor least.
pub fn panel_default_width(available_width: f32) -> f32 {
    match panel_placement(available_width, 0.0, PANEL_WIDTH_PX) {
        PanelPlacement::Docked => PANEL_WIDTH_PX,
        PanelPlacement::Overlay => PANEL_MIN_PX,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageTone {
    Calm,
    Warning,
    Danger,
}

/// One provider on the rail.
#[derive(Clone, Debug, PartialEq)]
pub struct OrbitRailItem {
    pub provider: SharedString,
    pub name: SharedString,
    pub logo: Option<IconName>,
    pub state: OrbitAvatarState,
    pub pending_review: usize,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrbitRailScene {
    pub items: Vec<OrbitRailItem>,
    /// Providers past [`MAX_RAIL_AVATARS`].
    pub hidden: usize,
    pub usage_fraction: f32,
    pub usage_tone: UsageTone,
    pub usage_label: SharedString,
    /// Fixes the satellite angle and stops every loop, for goldens.
    pub frozen_orbit_angle: Option<f32>,
}

type ProviderHandler = Rc<dyn Fn(&SharedString, &mut Window, &mut App)>;
type PlainHandler = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone, Default)]
pub struct OrbitRailHandlers {
    pub on_select: Option<ProviderHandler>,
    pub on_overflow: Option<PlainHandler>,
    pub on_new_session: Option<PlainHandler>,
}

#[derive(IntoElement)]
pub struct OrbitRailView {
    scene: OrbitRailScene,
    handlers: OrbitRailHandlers,
}

pub fn orbit_rail(scene: OrbitRailScene, handlers: OrbitRailHandlers) -> OrbitRailView {
    OrbitRailView { scene, handlers }
}

impl RenderOnce for OrbitRailView {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        let scene = self.scene;
        let handlers = self.handlers;
        let frozen = scene.frozen_orbit_angle;
        let usage_color = match scene.usage_tone {
            UsageTone::Calm => colors.text_muted,
            UsageTone::Warning => status.warning,
            UsageTone::Danger => status.error,
        };
        v_flex()
            .id("orbit-rail")
            .h_full()
            .w(px(RAIL_WIDTH_PX))
            .flex_none()
            .items_center()
            .gap(px(RAIL_GAP_PX))
            .pt(px(RAIL_PADDING_PX))
            .pb(px(RAIL_PADDING_PX))
            .bg(colors.background)
            .border_l_1()
            .border_color(colors.border_variant)
            .children(scene.items.into_iter().map(|item| {
                let on_select = handlers.on_select.clone();
                let provider = item.provider.clone();
                let label = item.state.visible_label().map_or_else(
                    || item.name.clone(),
                    |label| SharedString::from(format!("{} · {label}", item.name)),
                );
                div()
                    .id(SharedString::from(format!(
                        "orbit-provider-{}",
                        item.provider
                    )))
                    .debug_selector({
                        let provider = item.provider.clone();
                        move || format!("orbit-provider-{provider}")
                    })
                    .flex_none()
                    .cursor_pointer()
                    .tooltip(Tooltip::text(label))
                    .child(
                        OrbitAvatar::new(
                            SharedString::from(format!("orbit-avatar-{}", item.provider)),
                            item.name,
                        )
                        .logo(item.logo)
                        .diameter(px(RAIL_AVATAR_PX))
                        .state(item.state)
                        .pending_review(item.pending_review)
                        .selected(item.selected)
                        .on_rail(true)
                        .frozen_orbit_angle(frozen),
                    )
                    .when_some(on_select, |this, on_select| {
                        this.on_click(move |_event, window, cx| on_select(&provider, window, cx))
                    })
            }))
            .when(scene.hidden > 0, |rail| {
                let on_overflow = handlers.on_overflow.clone();
                let label = overflow_label(scene.hidden);
                rail.child(
                    div()
                        .id("orbit-rail-overflow")
                        .debug_selector(|| "orbit-rail-overflow".into())
                        .role(Role::Button)
                        .aria_label(SharedString::from(format!("{} more agents", scene.hidden)))
                        .size(px(RAIL_AVATAR_PX))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(cx.theme().moon().surface_elevated)
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(colors.text_muted)
                        .child(label)
                        .when_some(on_overflow, |this, on_overflow| {
                            this.on_click(move |_event, window, cx| on_overflow(window, cx))
                        }),
                )
            })
            .child(div().flex_1())
            .child({
                let on_new_session = handlers.on_new_session.clone();
                div()
                    .id("orbit-new-session")
                    .debug_selector(|| "orbit-new-session".into())
                    .role(Role::Button)
                    .aria_label(SharedString::new_static("New session"))
                    .size(px(RAIL_AVATAR_PX))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|style| style.bg(colors.ghost_element_hover))
                    .tooltip(Tooltip::text("New session"))
                    .child(
                        Icon::new(IconName::Plus)
                            .size(IconSize::Small)
                            .color(Color::Custom(colors.text_placeholder)),
                    )
                    .when_some(on_new_session, |this, on_new_session| {
                        this.on_click(move |_event, window, cx| on_new_session(window, cx))
                    })
            })
            .child(
                div()
                    .id("orbit-usage")
                    .role(Role::Image)
                    .aria_label(scene.usage_label.clone())
                    .tooltip(Tooltip::text(scene.usage_label))
                    .flex_none()
                    .child(usage_ring(scene.usage_fraction, usage_color)),
            )
    }
}

/// The 16px usage ring of the card: a 2px track at 30% and a round-capped arc from 12 o'clock.
pub fn usage_ring(fraction: f32, color: Hsla) -> impl IntoElement {
    let fraction = fraction.clamp(0.0, 1.0);
    let track = color.opacity(0.3);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let center = bounds.center();
            let mut arc_path = |fraction: f32, color: Hsla| {
                if fraction <= 0.0 {
                    return;
                }
                let steps = (48.0 * fraction).ceil().max(2.0) as usize;
                let mut path = PathBuilder::stroke(px(2.));
                for step in 0..=steps {
                    let angle = -FRAC_PI_2 + TAU * fraction * step as f32 / steps as f32;
                    let position = point(
                        center.x + px(6.5 * angle.cos()),
                        center.y + px(6.5 * angle.sin()),
                    );
                    if step == 0 {
                        path.move_to(position);
                    } else {
                        path.line_to(position);
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            };
            arc_path(1.0, track);
            arc_path(fraction, color);
        },
    )
    .size(px(USAGE_RING_PX))
    .flex_none()
}

struct OrbitClock {
    started_at: Instant,
    lease: Option<LoopLease>,
    last_angle: f32,
    settling: Option<(f32, Instant)>,
    was_running: bool,
}

struct OrbitMotion {
    satellite_angle: Option<f32>,
    breath_opacity: f32,
}

fn needs_you_breath_opacity(elapsed: Duration) -> f32 {
    let cycle = NEEDS_YOU_BREATH.as_secs_f32();
    let position = (elapsed.as_secs_f32() / cycle).rem_euclid(1.0);
    let phase = if position <= 0.5 {
        position * 2.0
    } else {
        (1.0 - position) * 2.0
    };
    1.0 - 0.5 * (MoonEasing::Tide.curve())(phase)
}

fn orbit_motion(
    id: &ElementId,
    state: OrbitAvatarState,
    selected: bool,
    frozen_orbit_angle: Option<f32>,
    window: &mut Window,
    cx: &mut App,
) -> OrbitMotion {
    let running = state == OrbitAvatarState::Running;
    if let Some(angle) = frozen_orbit_angle {
        return OrbitMotion {
            satellite_angle: running.then_some(angle),
            breath_opacity: 1.0,
        };
    }
    let clock = window.use_keyed_state((id.clone(), "orbit_avatar_clock"), cx, |_, _| OrbitClock {
        started_at: Instant::now(),
        lease: None,
        last_angle: -FRAC_PI_2,
        settling: None,
        was_running: false,
    });
    let reduced = ui::reduced(cx);
    let loop_kind = if selected {
        LoopKind::OrbitFocusedSession
    } else {
        LoopKind::AgentAvatar
    };
    clock.update(cx, |clock, cx| {
        let looping = !reduced
            && matches!(
                state,
                OrbitAvatarState::Running | OrbitAvatarState::NeedsYou
            );
        if looping {
            if clock.lease.as_ref().is_none_or(|lease| !lease.is_active()) {
                clock.lease = LoopBudget::acquire(window, cx, loop_kind);
            }
            if let Some(lease) = &clock.lease {
                lease.request_frame_if_due(window);
            }
        } else {
            clock.lease = None;
        }
        let elapsed = clock.started_at.elapsed();
        let satellite_angle = if running {
            if !clock.was_running {
                clock.started_at = Instant::now();
                clock.settling = None;
            }
            let angle = if clock.lease.is_some() {
                let turns = (clock.started_at.elapsed().as_secs_f32()
                    / MoonDuration::ORBIT.as_secs_f32())
                .rem_euclid(1.0);
                -FRAC_PI_2 + turns * TAU
            } else {
                -FRAC_PI_2
            };
            clock.last_angle = angle;
            Some(angle)
        } else {
            if clock.was_running && !reduced {
                clock.settling = Some((clock.last_angle, Instant::now()));
            }
            match clock.settling {
                Some((from, started_at)) => match ui::settle_angle(from, started_at.elapsed()) {
                    Some(angle) => {
                        window.request_animation_frame();
                        Some(angle)
                    }
                    None => {
                        clock.settling = None;
                        None
                    }
                },
                None => None,
            }
        };
        clock.was_running = running;
        let breath_opacity = if state == OrbitAvatarState::NeedsYou && clock.lease.is_some() {
            needs_you_breath_opacity(elapsed)
        } else {
            1.0
        };
        OrbitMotion {
            satellite_angle,
            breath_opacity,
        }
    })
}

/// The round provider avatar of the Orbit card: 28 on the rail, 20 in the header.
#[derive(IntoElement)]
pub struct OrbitAvatar {
    id: ElementId,
    name: SharedString,
    logo: Option<IconName>,
    diameter: Pixels,
    state: OrbitAvatarState,
    pending_review: usize,
    selected: bool,
    on_rail: bool,
    frozen_orbit_angle: Option<f32>,
}

impl OrbitAvatar {
    pub fn new(id: impl Into<ElementId>, name: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            logo: None,
            diameter: px(RAIL_AVATAR_PX),
            state: OrbitAvatarState::Idle,
            pending_review: 0,
            selected: false,
            on_rail: false,
            frozen_orbit_angle: None,
        }
    }

    pub fn logo(mut self, logo: Option<IconName>) -> Self {
        self.logo = logo;
        self
    }

    pub fn diameter(mut self, diameter: Pixels) -> Self {
        self.diameter = diameter;
        self
    }

    pub fn state(mut self, state: OrbitAvatarState) -> Self {
        self.state = state;
        self
    }

    pub fn pending_review(mut self, pending_review: usize) -> Self {
        self.pending_review = pending_review;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Rail avatars carry the state shapes and dim their glyph while idle; the header avatar is
    /// the bare disc.
    pub fn on_rail(mut self, on_rail: bool) -> Self {
        self.on_rail = on_rail;
        self
    }

    pub fn frozen_orbit_angle(mut self, angle: Option<f32>) -> Self {
        self.frozen_orbit_angle = angle;
        self
    }
}

fn ring(diameter: Pixels, offset: f32, width: f32, color: Hsla) -> gpui::Div {
    div()
        .absolute()
        .top(px(-offset))
        .left(px(-offset))
        .size(diameter + px(offset * 2.0))
        .rounded_full()
        .border(px(width))
        .border_color(color)
}

fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

impl RenderOnce for OrbitAvatar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let motion = if self.on_rail {
            orbit_motion(
                &self.id,
                self.state,
                self.selected,
                self.frozen_orbit_angle,
                window,
                cx,
            )
        } else {
            OrbitMotion {
                satellite_angle: None,
                breath_opacity: 1.0,
            }
        };
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        let moon = cx.theme().moon().clone();
        let diameter = self.diameter;
        let diameter_px = f32::from(diameter);
        let state = self.state;
        let on_rail = self.on_rail;
        let filled = on_rail && state == OrbitAvatarState::Done;
        let glyph_color = if filled {
            moon.text_on_agent
        } else if !on_rail {
            colors.text
        } else {
            match state {
                OrbitAvatarState::Idle => colors.text_muted,
                OrbitAvatarState::Unavailable => colors.text_disabled,
                _ => colors.text,
            }
        };
        let glyph_px = diameter_px * 0.56;
        let glyph = match self.logo {
            Some(logo) => Icon::new(logo)
                .size(IconSize::Custom(rems_from_px(glyph_px)))
                .color(Color::Custom(glyph_color))
                .into_any_element(),
            None => div()
                .text_size(px((glyph_px * 0.72).max(8.5)))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(glyph_color)
                .child(initials(self.name.as_ref()))
                .into_any_element(),
        };
        let label = if self.pending_review > 0 {
            format!(
                "{}, {} to review",
                avatar_accessible_label(self.name.as_ref(), state),
                self.pending_review
            )
        } else {
            avatar_accessible_label(self.name.as_ref(), state)
        };
        let corner = |right: f32, bottom: f32, child: AnyElement| {
            div()
                .absolute()
                .right(px(right))
                .bottom(px(bottom))
                .child(child)
        };
        let show_review = on_rail
            && self.pending_review > 0
            && matches!(state, OrbitAvatarState::Idle | OrbitAvatarState::Done);
        div()
            .id(self.id)
            .role(Role::Image)
            .aria_label(SharedString::from(label))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(diameter)
            .rounded_full()
            .bg(if filled {
                moon.accent_agent
            } else {
                moon.surface_elevated
            })
            .child(glyph)
            .when(on_rail && self.selected, |avatar| {
                avatar.child(ring(diameter, 3.5, 1.5, colors.border_focused))
            })
            .when(on_rail, |avatar| match state {
                OrbitAvatarState::Running => {
                    avatar.child(ring(diameter, ORBIT_OFFSET_PX, 1.0, moon.accent_agent_glow))
                }
                OrbitAvatarState::NeedsSignIn => avatar
                    .child(ring(diameter, 1.5, 1.5, status.warning))
                    .child(corner(
                        -4.,
                        -5.,
                        StatusGlyph::new(StatusGlyphKind::WarningTriangle)
                            .size(px(9.))
                            .color(status.warning)
                            .into_any_element(),
                    )),
                OrbitAvatarState::Error => avatar
                    .child(ring(diameter, 1.5, 1.5, status.error))
                    .child(corner(
                        -5.,
                        -6.,
                        div()
                            .rounded_full()
                            .bg(colors.background)
                            .child(
                                StatusGlyph::new(StatusGlyphKind::Error)
                                    .size(px(10.))
                                    .color(status.error),
                            )
                            .into_any_element(),
                    )),
                OrbitAvatarState::NeedsYou => avatar.child(corner(
                    -3.,
                    -3.,
                    div()
                        .size(px(NEEDS_YOU_DOT_PX))
                        .rounded_full()
                        .bg(moon.accent_agent)
                        .opacity(motion.breath_opacity)
                        .shadow(vec![BoxShadow {
                            color: colors.background,
                            offset: point(px(0.), px(0.)),
                            blur_radius: px(0.),
                            spread_radius: px(2.),
                            inset: false,
                        }])
                        .into_any_element(),
                )),
                OrbitAvatarState::Unavailable => {
                    avatar.child(ring(diameter, 0.0, 1.0, colors.text_disabled))
                }
                OrbitAvatarState::Idle | OrbitAvatarState::Done => avatar,
            })
            .when(show_review, |avatar| {
                avatar.child(corner(
                    -4.,
                    -5.,
                    StatusGlyph::new(StatusGlyphKind::AgentUnreviewed)
                        .size(px(9.))
                        .into_any_element(),
                ))
            })
            .when_some(motion.satellite_angle, |avatar, angle| {
                let radius = diameter_px / 2.0 + ORBIT_OFFSET_PX;
                let center = diameter_px / 2.0;
                avatar.child(
                    div()
                        .absolute()
                        .left(px(center + radius * angle.cos() - SATELLITE_PX / 2.0))
                        .top(px(center + radius * angle.sin() - SATELLITE_PX / 2.0))
                        .size(px(SATELLITE_PX))
                        .rounded_full()
                        .bg(moon.accent_agent)
                        .shadow(vec![BoxShadow {
                            color: moon.accent_agent_glow,
                            offset: point(px(0.), px(0.)),
                            blur_radius: px(8.),
                            spread_radius: px(0.),
                            inset: false,
                        }]),
                )
            })
    }
}

/// The header of one Orbit panel: avatar, agent ▾, model ▾, usage ring, menu.
#[derive(Clone, Debug, PartialEq)]
pub struct OrbitHeaderScene {
    pub name: SharedString,
    pub logo: Option<IconName>,
    /// `None` hides the model control (no session, or the agent has no model choice yet).
    pub model: Option<SharedString>,
    /// Context used by the open session; `None` hides the ring.
    pub usage_fraction: Option<f32>,
    pub usage_tone: UsageTone,
}

/// Live controls that replace the static ones. A `None` slot draws the card's static control,
/// which is what the goldens use.
#[derive(Default)]
pub struct OrbitHeaderSlots {
    pub agent: Option<AnyElement>,
    pub model: Option<AnyElement>,
    pub usage: Option<AnyElement>,
    pub actions: Option<AnyElement>,
}

#[derive(IntoElement)]
pub struct OrbitHeaderView {
    scene: OrbitHeaderScene,
    slots: OrbitHeaderSlots,
}

pub fn orbit_header(scene: OrbitHeaderScene, slots: OrbitHeaderSlots) -> OrbitHeaderView {
    OrbitHeaderView { scene, slots }
}

fn chevron(color: Hsla) -> impl IntoElement {
    Icon::new(IconName::ChevronDown)
        .size(IconSize::XSmall)
        .color(Color::Custom(color))
}

/// "Claude Code ▾": 13px semibold `text-primary`.
pub fn header_agent_label(name: SharedString, cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    h_flex()
        .flex_none()
        .gap(px(2.))
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text)
        .child(name)
        .child(chevron(colors.text))
}

/// "Sonnet 4.5 ▾": 12px `text-tertiary`.
pub fn header_model_label(model: SharedString, cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    h_flex()
        .min_w(px(0.))
        .gap(px(2.))
        .text_size(px(12.))
        .text_color(colors.text_placeholder)
        .child(div().min_w(px(0.)).truncate().child(model))
        .child(chevron(colors.text_placeholder))
}

/// The ring and "62%": 11px medium `text-secondary`, or the status colour past the thresholds.
pub fn header_usage(fraction: f32, tone: UsageTone, cx: &App) -> gpui::Div {
    let color = match tone {
        UsageTone::Calm => cx.theme().colors().text_muted,
        UsageTone::Warning => cx.theme().status().warning,
        UsageTone::Danger => cx.theme().status().error,
    };
    h_flex()
        .flex_none()
        .gap(px(4.))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(usage_ring(fraction, color))
        .child(format!("{:.0}%", fraction.clamp(0.0, 1.0) * 100.0))
}

/// One 24px `text-tertiary` header action (☰, ⋯, ✕).
pub fn header_action_icon(icon: IconName, cx: &App) -> gpui::Div {
    div()
        .w(px(24.))
        .h(px(24.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .child(
            Icon::new(icon)
                .size(IconSize::Small)
                .color(Color::Custom(cx.theme().colors().text_placeholder)),
        )
}

impl RenderOnce for OrbitHeaderView {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let moon = cx.theme().moon().clone();
        let scene = self.scene;
        let slots = self.slots;
        let agent = slots
            .agent
            .unwrap_or_else(|| header_agent_label(scene.name.clone(), cx).into_any_element());
        let model = slots.model.or_else(|| {
            scene
                .model
                .clone()
                .map(|model| header_model_label(model, cx).into_any_element())
        });
        let usage = slots.usage.or_else(|| {
            scene
                .usage_fraction
                .map(|fraction| header_usage(fraction, scene.usage_tone, cx).into_any_element())
        });
        let actions = slots.actions.unwrap_or_else(|| {
            h_flex()
                .flex_none()
                .gap(px(8.))
                .child(header_action_icon(IconName::Menu, cx))
                .child(header_action_icon(IconName::Ellipsis, cx))
                .child(header_action_icon(IconName::Close, cx))
                .into_any_element()
        });
        h_flex()
            .id("orbit-header")
            .flex_none()
            .h(px(HEADER_HEIGHT_PX))
            .w_full()
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .bg(moon.surface_panel)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                OrbitAvatar::new("orbit-header-avatar", scene.name.clone())
                    .logo(scene.logo)
                    .diameter(px(HEADER_AVATAR_PX)),
            )
            .child(agent)
            .children(model)
            .child(div().flex_1().min_w(px(0.)))
            .children(usage)
            .child(actions)
    }
}

/// The 32px strip under the header: session title, then a muted meta such as "2m".
pub fn session_strip(title: SharedString, meta: Option<SharedString>, cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    h_flex()
        .flex_none()
        .h(px(SESSION_STRIP_HEIGHT_PX))
        .w_full()
        .px(px(12.))
        .gap(px(8.))
        .bg(cx.theme().moon().surface_panel)
        .border_b_1()
        .border_color(colors.border_variant)
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text)
        .child(div().flex_1().min_w(px(0.)).truncate().child(title))
        .children(meta.map(|meta| {
            div()
                .flex_none()
                .text_size(px(11.))
                .text_color(colors.text_placeholder)
                .child(meta)
        }))
}

/// The rail and header of the four Orbit card cells, for goldens.
pub mod fixtures {
    use super::*;

    const USAGE_LABEL: &str = "Usage across agents 34%";
    /// Two o'clock, where the card draws the satellite.
    const ORBIT_ANGLE: f32 = -std::f32::consts::FRAC_PI_6;

    fn item(
        provider: &'static str,
        name: &'static str,
        logo: IconName,
        state: OrbitAvatarState,
    ) -> OrbitRailItem {
        OrbitRailItem {
            provider: SharedString::new_static(provider),
            name: SharedString::new_static(name),
            logo: Some(logo),
            state,
            pending_review: 0,
            selected: false,
        }
    }

    fn rail(items: Vec<OrbitRailItem>) -> OrbitRailScene {
        OrbitRailScene {
            items,
            hidden: 0,
            usage_fraction: 0.34,
            usage_tone: UsageTone::Calm,
            usage_label: SharedString::new_static(USAGE_LABEL),
            frozen_orbit_angle: Some(ORBIT_ANGLE),
        }
    }

    fn header(
        name: &'static str,
        logo: IconName,
        model: &'static str,
        usage_fraction: Option<f32>,
    ) -> OrbitHeaderScene {
        OrbitHeaderScene {
            name: SharedString::new_static(name),
            logo: Some(logo),
            model: Some(SharedString::new_static(model)),
            usage_fraction,
            usage_tone: UsageTone::Calm,
        }
    }

    fn claude(state: OrbitAvatarState) -> OrbitRailItem {
        item("claude_code", "Claude Code", IconName::AgentClaude, state)
    }

    fn codex(state: OrbitAvatarState) -> OrbitRailItem {
        item("codex", "Codex", IconName::AgentCodex, state)
    }

    fn antigravity(state: OrbitAvatarState) -> OrbitRailItem {
        item(
            "antigravity",
            "Antigravity",
            IconName::AgentAntigravity,
            state,
        )
    }

    fn selected(mut item: OrbitRailItem) -> OrbitRailItem {
        item.selected = true;
        item
    }

    pub fn empty_rail() -> OrbitRailScene {
        rail(vec![
            selected(claude(OrbitAvatarState::Idle)),
            codex(OrbitAvatarState::Idle),
        ])
    }

    pub fn empty_header() -> OrbitHeaderScene {
        header("Claude Code", IconName::AgentClaude, "Sonnet 4.5", None)
    }

    pub fn working_rail() -> OrbitRailScene {
        let mut reviewed = antigravity(OrbitAvatarState::Idle);
        reviewed.pending_review = 2;
        rail(vec![
            selected(claude(OrbitAvatarState::Running)),
            codex(OrbitAvatarState::NeedsYou),
            reviewed,
        ])
    }

    pub fn working_header() -> OrbitHeaderScene {
        header(
            "Claude Code",
            IconName::AgentClaude,
            "Sonnet 4.5",
            Some(0.62),
        )
    }

    pub fn error_rail() -> OrbitRailScene {
        rail(vec![
            claude(OrbitAvatarState::Idle),
            codex(OrbitAvatarState::Error),
            antigravity(OrbitAvatarState::Idle),
        ])
    }

    pub fn error_header() -> OrbitHeaderScene {
        header("Codex", IconName::AgentCodex, "gpt-5 codex", None)
    }

    pub fn sign_in_rail() -> OrbitRailScene {
        rail(vec![
            claude(OrbitAvatarState::Idle),
            antigravity(OrbitAvatarState::NeedsSignIn),
            codex(OrbitAvatarState::Idle),
        ])
    }

    pub fn sign_in_header() -> OrbitHeaderScene {
        header(
            "Antigravity",
            IconName::AgentAntigravity,
            "Gemini 3 Pro",
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orbit_measures_follow_the_card() {
        assert_eq!(RAIL_WIDTH_PX, 44.0);
        assert_eq!(HEADER_HEIGHT_PX, 44.0);
        assert_eq!(RAIL_AVATAR_PX, 28.0);
        assert_eq!(HEADER_AVATAR_PX, 20.0);
        assert_eq!(MAX_RAIL_AVATARS, 8);
        assert_eq!(PANEL_WIDTH_PX, 400.0);
        assert_eq!(PANEL_MIN_PX, 320.0);
        assert_eq!(EDITOR_MIN_PX, 560.0);
        assert_eq!(NEEDS_YOU_BREATH, Duration::from_secs(2));
    }

    #[test]
    fn urgency_orders_needs_you_first_and_idle_last() {
        let mut states = [
            OrbitAvatarState::Idle,
            OrbitAvatarState::Done,
            OrbitAvatarState::Running,
            OrbitAvatarState::NeedsSignIn,
            OrbitAvatarState::Error,
            OrbitAvatarState::NeedsYou,
            OrbitAvatarState::Unavailable,
        ];
        states.sort_by_key(|state| std::cmp::Reverse(state.urgency()));
        assert_eq!(
            states,
            [
                OrbitAvatarState::NeedsYou,
                OrbitAvatarState::Error,
                OrbitAvatarState::NeedsSignIn,
                OrbitAvatarState::Running,
                OrbitAvatarState::Done,
                OrbitAvatarState::Unavailable,
                OrbitAvatarState::Idle,
            ]
        );
    }

    #[test]
    fn accessible_labels_name_the_agent_and_its_state() {
        assert_eq!(
            avatar_accessible_label("Claude Code", OrbitAvatarState::Running),
            "Claude Code, working"
        );
        assert_eq!(
            avatar_accessible_label("Codex", OrbitAvatarState::NeedsYou),
            "Codex, needs your decision"
        );
        assert_eq!(
            avatar_accessible_label("Antigravity", OrbitAvatarState::NeedsSignIn),
            "Antigravity, needs sign-in"
        );
        assert_eq!(
            OrbitAvatarState::NeedsYou.visible_label(),
            Some("Needs you")
        );
        assert_eq!(
            OrbitAvatarState::NeedsSignIn.visible_label(),
            Some("Sign in")
        );
        assert_eq!(OrbitAvatarState::Running.visible_label(), None);
    }

    #[test]
    fn overflow_item_counts_hidden_providers() {
        assert_eq!(overflow_label(3), "+3");
    }

    #[test]
    fn panel_overlays_once_the_editor_would_drop_under_560() {
        assert_eq!(
            panel_placement(1200.0, 240.0, 400.0),
            PanelPlacement::Docked
        );
        assert_eq!(
            panel_placement(1199.0, 240.0, 400.0),
            PanelPlacement::Overlay
        );
        assert_eq!(panel_placement(960.0, 0.0, 400.0), PanelPlacement::Docked);
        assert_eq!(panel_placement(959.0, 0.0, 400.0), PanelPlacement::Overlay);
    }

    #[test]
    fn panel_defaults_to_400_and_narrows_only_where_it_would_overlay() {
        assert_eq!(panel_default_width(1440.0), 400.0);
        assert_eq!(panel_default_width(960.0), 400.0);
        assert_eq!(panel_default_width(900.0), 320.0);
    }

    #[test]
    fn needs_you_dot_breathes_between_half_and_full() {
        assert_eq!(needs_you_breath_opacity(Duration::ZERO), 1.0);
        let dip = needs_you_breath_opacity(NEEDS_YOU_BREATH / 2);
        assert!((dip - 0.5).abs() < 0.01, "{dip}");
    }

    #[test]
    fn card_fixtures_cover_the_four_cells() {
        assert!(fixtures::empty_rail().items[0].selected);
        assert_eq!(fixtures::empty_header().usage_fraction, None);
        assert_eq!(
            fixtures::working_rail().items[1].state,
            OrbitAvatarState::NeedsYou
        );
        assert_eq!(fixtures::working_header().usage_fraction, Some(0.62));
        assert_eq!(
            fixtures::error_rail().items[1].state,
            OrbitAvatarState::Error
        );
        assert_eq!(
            fixtures::sign_in_rail().items[1].state,
            OrbitAvatarState::NeedsSignIn
        );
    }
}
