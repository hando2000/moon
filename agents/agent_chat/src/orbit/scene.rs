//! Pure Orbit rail and header scenes (Orbit and AgentAvatar cards). They take plain data so the
//! live rail, the live panel header and the visual goldens all draw the same elements.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, BoxShadow, ElementId, FontWeight, Hsla, IntoElement, ParentElement, Pixels,
    RenderOnce, Role, SharedString, Window, div, point, px,
};
use theme::ActiveTheme as _;
use ui::{
    IconName, LoopBudget, LoopKind, LoopLease, MoonDuration, MoonEasing, StatusGlyph,
    StatusGlyphKind, Tooltip, prelude::*,
};

/// Orbit rail width (07 §6).
pub const RAIL_WIDTH_PX: f32 = 44.0;
/// Orbit panel header height.
pub const HEADER_HEIGHT_PX: f32 = 40.0;
/// Avatar disc on the rail (C.5.6).
pub const RAIL_AVATAR_PX: f32 = 28.0;
/// Provider mark in the panel header.
pub const HEADER_LOGO_PX: f32 = 14.0;
/// The open tab grows between these widths.
pub const ACTIVE_TAB_MIN_PX: f32 = 176.0;
pub const ACTIVE_TAB_MAX_PX: f32 = 230.0;
/// Room one background tab takes.
pub const TAB_PX: f32 = 104.0;
/// Avatars shown before the overflow item (C.5.6).
pub const MAX_RAIL_AVATARS: usize = 8;
/// Default Orbit panel width (07 §6).
pub const PANEL_WIDTH_PX: f32 = 400.0;
/// Minimum Orbit panel width.
pub const PANEL_MIN_PX: f32 = 320.0;
/// Below this editor width the panel overlays the editor instead of squeezing it.
pub const EDITOR_MIN_PX: f32 = 560.0;

/// ⋯ and ✕, with their padding.
const HEADER_ACTIONS_PX: f32 = 100.0;
/// The "+N ▾" button and the gap before it.
const OVERFLOW_PX: f32 = 64.0;
const RAIL_GAP_PX: f32 = 14.0;
const RAIL_PADDING_PX: f32 = 12.0;
const ORBIT_OFFSET_PX: f32 = 4.0;
const SATELLITE_PX: f32 = 6.0;
const NEEDS_YOU_DOT_PX: f32 = 9.0;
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

/// One provider on the rail.
#[derive(Clone, Debug, PartialEq)]
pub struct OrbitRailItem {
    pub provider: SharedString,
    pub name: SharedString,
    pub logo: Option<IconName>,
    pub state: OrbitAvatarState,
    pub pending_review: usize,
    pub selected: bool,
    /// "5-hour 27% · Weekly 12%", shown in the tooltip.
    pub limits: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrbitRailScene {
    pub items: Vec<OrbitRailItem>,
    /// Providers past [`MAX_RAIL_AVATARS`].
    pub hidden: usize,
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
        let scene = self.scene;
        let handlers = self.handlers;
        let frozen = scene.frozen_orbit_angle;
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
                    .map(|this| match item.limits.clone() {
                        Some(limits) => this.tooltip(move |_, cx| {
                            Tooltip::with_meta(label.clone(), None, limits.clone(), cx)
                        }),
                        None => this.tooltip(Tooltip::text(label)),
                    })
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
    }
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

/// One chat in the panel header.
#[derive(Clone, Debug, PartialEq)]
pub struct OrbitHeaderTab {
    pub title: SharedString,
    pub logo: Option<IconName>,
    pub needs_you: bool,
}

/// The header of the Orbit panel: the chat's name, or a tab for each chat once there are two.
#[derive(Clone, Debug, PartialEq)]
pub struct OrbitHeaderScene {
    /// The tabs that fit. The first one is the open chat.
    pub tabs: Vec<OrbitHeaderTab>,
    /// Chats behind the "+N" button.
    pub hidden: usize,
    pub hidden_needs_you: bool,
    /// "2m", drawn after the name while there is only one chat.
    pub meta: Option<SharedString>,
}

#[derive(IntoElement)]
pub struct OrbitHeaderView {
    scene: OrbitHeaderScene,
}

pub fn orbit_header(scene: OrbitHeaderScene) -> OrbitHeaderView {
    OrbitHeaderView { scene }
}

/// Which tabs of `count` fit in a header `width` wide, in tab order. The open chat always does.
pub fn visible_tabs(width: f32, count: usize, active: usize) -> Vec<usize> {
    let everything = width - HEADER_ACTIONS_PX - ACTIVE_TAB_MIN_PX;
    let others = count.saturating_sub(1);
    let room = if everything >= others as f32 * TAB_PX {
        others
    } else {
        ((everything - OVERFLOW_PX).max(0.) / TAB_PX) as usize
    };
    let mut visible: Vec<usize> = (0..count)
        .filter(|index| *index != active)
        .take(room)
        .chain((active < count).then_some(active))
        .collect();
    visible.sort_unstable();
    visible
}

pub fn header_frame(cx: &App) -> gpui::Div {
    h_flex()
        .flex_none()
        .h(px(HEADER_HEIGHT_PX))
        .w_full()
        .items_center()
        .bg(cx.theme().moon().surface_panel)
        .border_b_1()
        .border_color(cx.theme().colors().border_variant)
}

pub fn header_logo(logo: Option<IconName>, color: Hsla) -> impl IntoElement {
    div().flex_none().children(logo.map(|logo| {
        Icon::new(logo)
            .size(IconSize::Custom(rems_from_px(HEADER_LOGO_PX)))
            .color(Color::Custom(color))
    }))
}

/// The provider mark, the chat's name and a quiet meta such as "2m".
pub fn header_title(
    logo: Option<IconName>,
    title: impl IntoElement,
    meta: Option<SharedString>,
    cx: &App,
) -> gpui::Div {
    let colors = cx.theme().colors();
    h_flex()
        .flex_1()
        .min_w_0()
        .pl(px(12.))
        .gap(px(8.))
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text)
        .child(header_logo(logo, colors.text))
        .child(div().min_w_0().truncate().child(title))
        .children(meta.map(|meta| {
            div()
                .flex_none()
                .text_size(px(11.))
                .font_weight(FontWeight::NORMAL)
                .text_color(colors.text_placeholder)
                .child(meta)
        }))
}

/// The box of one tab. The open tab takes the transcript's surface and a Selene underline.
pub fn header_tab_frame(
    id: impl Into<ElementId>,
    active: bool,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let colors = cx.theme().colors();
    let hover = colors.text;
    h_flex()
        .id(id)
        .relative()
        .h(px(HEADER_HEIGHT_PX - 1.))
        .px(px(12.))
        .gap(px(8.))
        .text_size(px(12.))
        .cursor_pointer()
        .map(|this| {
            if active {
                this.flex_1()
                    .min_w(px(ACTIVE_TAB_MIN_PX))
                    .max_w(px(ACTIVE_TAB_MAX_PX))
                    .bg(colors.editor_background)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.text)
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left(px(12.))
                            .right(px(12.))
                            .h(px(2.))
                            .rounded_full()
                            .bg(cx.theme().moon().accent_human),
                    )
            } else {
                this.flex_none()
                    .max_w(px(TAB_PX))
                    .text_color(colors.text_muted)
                    .hover(move |style| style.text_color(hover))
            }
        })
}

/// The Harvest dot of a chat that waits for a decision.
pub fn needs_you_dot(cx: &App) -> gpui::Div {
    div()
        .flex_none()
        .size(px(6.))
        .rounded_full()
        .bg(cx.theme().moon().accent_agent)
}

/// "+5 ▾": the chats that have no room, behind the button that lists them all.
pub fn header_overflow(hidden: usize, needs_you: bool, cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    h_flex()
        .flex_none()
        .h(px(24.))
        .px(px(8.))
        .gap(px(4.))
        .rounded(px(4.))
        .bg(cx.theme().moon().surface_elevated)
        .text_size(px(11.))
        .text_color(colors.text_muted)
        .when(needs_you, |this| this.child(needs_you_dot(cx)))
        .child(overflow_label(hidden))
        .child(
            Icon::new(IconName::ChevronDown)
                .size(IconSize::XSmall)
                .color(Color::Custom(colors.text_muted)),
        )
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

pub fn header_actions(actions: impl IntoIterator<Item = AnyElement>) -> gpui::Div {
    h_flex()
        .flex_none()
        .ml_auto()
        .px(px(8.))
        .gap(px(4.))
        .children(actions)
}

impl RenderOnce for OrbitHeaderView {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut scene = self.scene;
        let overflows = scene.hidden > 0;
        let single = scene.tabs.len() < 2 && !overflows;
        let frame = header_frame(cx).id("orbit-header");
        let frame = match (single, scene.tabs.pop()) {
            (true, Some(tab)) => frame.child(header_title(tab.logo, tab.title, scene.meta, cx)),
            (true, None) => frame,
            (false, last) => {
                let tabs = scene.tabs.into_iter().chain(last).enumerate();
                frame.children(tabs.map(|(index, tab)| {
                    header_tab_frame(("orbit-header-tab", index), index == 0, cx)
                        .child(header_logo(
                            tab.logo,
                            if index == 0 {
                                cx.theme().colors().text
                            } else {
                                cx.theme().colors().text_muted
                            },
                        ))
                        .child(div().min_w_0().truncate().child(tab.title))
                        .when(tab.needs_you, |this| this.child(needs_you_dot(cx)))
                }))
            }
        };
        frame
            .when(overflows, |this| {
                this.child(div().pl(px(8.)).child(header_overflow(
                    scene.hidden,
                    scene.hidden_needs_you,
                    cx,
                )))
            })
            .child(header_actions(
                (!overflows)
                    .then_some(IconName::Menu)
                    .into_iter()
                    .chain([IconName::Ellipsis, IconName::Close])
                    .map(|icon| header_action_icon(icon, cx).into_any_element()),
            ))
    }
}

/// The rail and header of the four Orbit card cells, for goldens.
pub mod fixtures {
    use super::*;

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
            limits: None,
        }
    }

    fn rail(items: Vec<OrbitRailItem>) -> OrbitRailScene {
        OrbitRailScene {
            items,
            hidden: 0,
            frozen_orbit_angle: Some(ORBIT_ANGLE),
        }
    }

    fn header(title: &'static str, logo: IconName, meta: Option<&'static str>) -> OrbitHeaderScene {
        OrbitHeaderScene {
            tabs: vec![OrbitHeaderTab {
                title: SharedString::new_static(title),
                logo: Some(logo),
                needs_you: false,
            }],
            hidden: 0,
            hidden_needs_you: false,
            meta: meta.map(SharedString::new_static),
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
        header("Claude Code", IconName::AgentClaude, None)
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

    /// Six chats in the default panel: the open one, and the rest behind "+5".
    pub fn working_header() -> OrbitHeaderScene {
        OrbitHeaderScene {
            hidden: 5,
            hidden_needs_you: true,
            ..header("Add retry to HTTP client", IconName::AgentClaude, None)
        }
    }

    pub fn error_rail() -> OrbitRailScene {
        rail(vec![
            claude(OrbitAvatarState::Idle),
            codex(OrbitAvatarState::Error),
            antigravity(OrbitAvatarState::Idle),
        ])
    }

    pub fn error_header() -> OrbitHeaderScene {
        header(
            "Write tests for parser",
            IconName::AgentCodex,
            Some("14:02"),
        )
    }

    pub fn sign_in_rail() -> OrbitRailScene {
        rail(vec![
            claude(OrbitAvatarState::Idle),
            antigravity(OrbitAvatarState::NeedsSignIn),
            codex(OrbitAvatarState::Idle),
        ])
    }

    pub fn sign_in_header() -> OrbitHeaderScene {
        header("Antigravity", IconName::AgentAntigravity, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orbit_measures_follow_the_card() {
        assert_eq!(RAIL_WIDTH_PX, 44.0);
        assert_eq!(HEADER_HEIGHT_PX, 40.0);
        assert_eq!(RAIL_AVATAR_PX, 28.0);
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
    fn the_open_tab_always_fits_and_the_rest_keep_their_order() {
        assert_eq!(visible_tabs(400.0, 6, 2), [2]);
        assert_eq!(visible_tabs(720.0, 6, 4), [0, 1, 2, 4]);
        assert_eq!(visible_tabs(400.0, 2, 0), [0, 1]);
        assert_eq!(visible_tabs(320.0, 2, 1), [1]);
        assert_eq!(visible_tabs(400.0, 0, 0), [] as [usize; 0]);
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
        assert_eq!(
            fixtures::working_rail().items[1].state,
            OrbitAvatarState::NeedsYou
        );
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
