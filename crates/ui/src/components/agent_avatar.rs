use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::time::{Duration, Instant};

use documented::Documented;
use gpui::{AnyView, BoxShadow, FontWeight, Hsla, PathBuilder, Role, canvas, point};

use crate::{
    LoopBudget, LoopKind, LoopLease, MoonDuration, MoonEasing, StatusGlyph, StatusGlyphKind,
    prelude::*,
};

/// Slower orbit period when the agent is thinking without running a tool (05 A-22).
pub const AGENT_AVATAR_THINKING_PERIOD: Duration = Duration::from_millis(3600);
/// Static 2 o'clock satellite angle (60° clockwise from 12 o'clock) for Reduce Motion fallback.
pub const AGENT_AVATAR_REDUCED_MOTION_ANGLE: f32 = -PI / 6.0;
/// 12 o'clock angle where the "Needs you" solid Harvest dot parks.
pub const AGENT_AVATAR_NEEDS_YOU_ANGLE: f32 = -FRAC_PI_2;

/// Canonical pixel sizes for [`AgentAvatar`] (05 A-22 & AgentError).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum AgentAvatarSize {
    /// 16px — inline tool row (orbit omits path, shows 3px satellite only).
    Inline16,
    /// 20px — list rows.
    List20,
    /// 24px — transcript rows (default).
    #[default]
    Transcript24,
    /// 32px — agent panel header.
    Header32,
    /// 48px — onboarding provider card.
    Card48,
    /// Custom square diameter in pixels.
    Custom(Pixels),
}

impl AgentAvatarSize {
    /// Returns the avatar disc diameter in pixels.
    pub fn pixels(self) -> Pixels {
        match self {
            Self::Inline16 => px(16.0),
            Self::List20 => px(20.0),
            Self::Transcript24 => px(24.0),
            Self::Header32 => px(32.0),
            Self::Card48 => px(48.0),
            Self::Custom(size) => size,
        }
    }

    /// Provider glyph diameter: canonical 56% of the avatar disc (07 §16).
    pub fn glyph_pixels(self) -> Pixels {
        let diameter: f32 = self.pixels().into();
        px((diameter * 0.56).clamp(9.0, 28.0))
    }

    /// Returns `true` when the orbit ring path should be drawn (`>= 20px`).
    pub fn shows_orbit_path(self) -> bool {
        self.pixels() >= px(20.0)
    }
}

/// Lifecycle state displayed by [`AgentAvatar`] and its [`OrbitIndicator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentAvatarState {
    #[default]
    Idle,
    /// Active tool execution — Harvest satellite orbits every 2.4s.
    Running,
    /// Reasoning without tool execution — Harvest satellite orbits every 3.6s, static path.
    Thinking,
    /// Waiting on human decision — solid 6px Harvest dot at 12 o'clock (never `!`, BR-23).
    NeedsYou,
    /// Turn completed — bottom-right `✓` badge.
    Done,
    /// Error — `status.error` ring plus bottom-right `⊗` badge.
    Error,
    /// Paused or queued — dashed orbit path, no satellite.
    Paused,
}

impl AgentAvatarState {
    /// Human-readable status text used in accessible labels.
    /// The state as VoiceOver reads it after the agent's name (AgentAvatar card README).
    pub fn a11y_state_label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running | Self::Thinking => "working",
            Self::NeedsYou => "needs your decision",
            Self::Done => "done",
            Self::Error => "error",
            Self::Paused => "paused",
        }
    }

    /// Returns `true` when this state animates via [`LoopBudget`].
    pub fn is_animated_loop(self) -> bool {
        matches!(self, Self::Running | Self::Thinking)
    }

    /// Returns the bottom-right corner status glyph when present.
    pub fn corner_glyph(self) -> Option<StatusGlyphKind> {
        match self {
            Self::Done => Some(StatusGlyphKind::Success),
            Self::Error => Some(StatusGlyphKind::Error),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum OrbitPhase {
    Orbiting { started_at: Instant },
    Settling { from: f32, started_at: Instant },
    Off,
}

struct OrbitLoopState {
    phase: OrbitPhase,
    lease: Option<LoopLease>,
    last_angle: f32,
}

/// Slides the satellite from `from` to 12 o'clock over 400ms `moon-ease`, then hides it.
pub fn settle_angle(from: f32, elapsed: Duration) -> Option<f32> {
    if elapsed >= MoonDuration::SLOW {
        return None;
    }
    let t =
        (MoonEasing::MoonEase.curve())(elapsed.as_secs_f32() / MoonDuration::SLOW.as_secs_f32());
    Some(lerp_radians(from, AGENT_AVATAR_NEEDS_YOU_ANGLE, t))
}

fn lerp_radians(from: f32, to: f32, t: f32) -> f32 {
    let mut delta = (to - from).rem_euclid(TAU);
    if delta > PI {
        delta -= TAU;
    }
    from + delta * t
}

fn orbit_satellite(
    id: &ElementId,
    state: AgentAvatarState,
    focused_session: bool,
    orbit_angle_override: Option<f32>,
    window: &mut Window,
    cx: &mut App,
) -> (Option<f32>, bool) {
    let state_entity = window.use_keyed_state((id.clone(), "agent_avatar_orbit"), cx, |_, _| {
        OrbitLoopState {
            phase: OrbitPhase::Off,
            lease: None,
            last_angle: AGENT_AVATAR_NEEDS_YOU_ANGLE,
        }
    });
    let animating = matches!(
        state,
        AgentAvatarState::Running | AgentAvatarState::Thinking
    );
    if animating {
        if let Some(angle) = orbit_angle_override {
            state_entity.update(cx, |orbit, _| {
                orbit.lease = None;
                orbit.phase = OrbitPhase::Off;
                orbit.last_angle = angle;
            });
            return (Some(angle), false);
        }
        if cx.reduce_motion() {
            state_entity.update(cx, |orbit, _| {
                orbit.lease = None;
                orbit.phase = OrbitPhase::Off;
            });
            return (Some(AGENT_AVATAR_REDUCED_MOTION_ANGLE), true);
        }
    } else if state == AgentAvatarState::NeedsYou {
        state_entity.update(cx, |orbit, _| {
            orbit.lease = None;
            orbit.phase = OrbitPhase::Off;
        });
        return (Some(AGENT_AVATAR_NEEDS_YOU_ANGLE), false);
    }

    let loop_kind = AgentAvatar::loop_kind(focused_session);
    let period = if state == AgentAvatarState::Thinking {
        AGENT_AVATAR_THINKING_PERIOD
    } else {
        MoonDuration::ORBIT
    };
    state_entity.update(cx, |orbit, cx| {
        if animating {
            if orbit.lease.as_ref().is_none_or(|lease| !lease.is_active()) {
                orbit.lease = LoopBudget::acquire(window, cx, loop_kind);
            }
            if orbit.lease.is_some() {
                if !matches!(orbit.phase, OrbitPhase::Orbiting { .. }) {
                    orbit.phase = OrbitPhase::Orbiting {
                        started_at: Instant::now(),
                    };
                }
                let OrbitPhase::Orbiting { started_at } = orbit.phase else {
                    return (Some(orbit.last_angle), false);
                };
                if let Some(lease) = &orbit.lease {
                    lease.request_frame_if_due(window);
                }
                let fraction =
                    (started_at.elapsed().as_secs_f32() / period.as_secs_f32()).rem_euclid(1.0);
                let angle = -FRAC_PI_2 + fraction * TAU;
                orbit.last_angle = angle;
                return (Some(angle), false);
            }
            (Some(orbit.last_angle), false)
        } else {
            orbit.lease = None;
            match orbit.phase {
                OrbitPhase::Orbiting { .. } => {
                    orbit.phase = OrbitPhase::Settling {
                        from: orbit.last_angle,
                        started_at: Instant::now(),
                    };
                    window.request_animation_frame();
                    (Some(orbit.last_angle), false)
                }
                OrbitPhase::Settling { from, started_at } => {
                    match settle_angle(from, started_at.elapsed()) {
                        Some(angle) => {
                            window.request_animation_frame();
                            orbit.last_angle = angle;
                            (Some(angle), false)
                        }
                        None => {
                            orbit.phase = OrbitPhase::Off;
                            (None, false)
                        }
                    }
                }
                OrbitPhase::Off => (None, false),
            }
        }
    })
}

/// Monochrome rounded-square agent avatar with Harvest orbit indicator and status badge.
///
/// Follows 07 §16 (monochrome provider glyph at 56% diameter, status-driven color) and
/// 05 A-22 (squircle radius `6px` to distinguish from circular human avatars, `LoopBudget`
/// enforced at 30fps, Reduce Motion static fallback at 2 o'clock).
#[derive(IntoElement, Documented, RegisterComponent)]
pub struct AgentAvatar {
    id: ElementId,
    name: SharedString,
    provider_icon: Option<IconName>,
    size: AgentAvatarSize,
    state: AgentAvatarState,
    focused_session: bool,
    orbit_angle_override: Option<f32>,
    tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView>>,
}

impl AgentAvatar {
    /// Creates a new [`AgentAvatar`] in [`AgentAvatarState::Idle`] at `24px`.
    pub fn new(id: impl Into<ElementId>, name: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            provider_icon: None,
            size: AgentAvatarSize::Transcript24,
            state: AgentAvatarState::Idle,
            focused_session: false,
            orbit_angle_override: None,
            tooltip: None,
        }
    }

    /// Sets the monochrome provider logo icon (e.g. `IconName::AgentClaude`).
    pub fn provider_icon(mut self, icon: impl Into<Option<IconName>>) -> Self {
        self.provider_icon = icon.into();
        self
    }

    /// Sets the avatar size preset.
    pub fn size(mut self, size: AgentAvatarSize) -> Self {
        self.size = size;
        self
    }

    /// Sets the current agent lifecycle state.
    pub fn state(mut self, state: AgentAvatarState) -> Self {
        self.state = state;
        self
    }

    /// Marks this avatar as belonging to the focused session, giving it highest [`LoopBudget`] priority.
    pub fn focused_session(mut self, focused: bool) -> Self {
        self.focused_session = focused;
        self
    }

    /// Fixes the orbit satellite angle in radians (`-PI/2` = 12 o'clock) for deterministic snapshots/tests.
    pub fn orbit_angle(mut self, radians: f32) -> Self {
        self.orbit_angle_override = Some(radians);
        self
    }

    /// Attaches a hover tooltip (e.g. `"Claude Code · Sonnet · running 2m"`).
    pub fn tooltip(mut self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(tooltip));
        self
    }

    /// Returns the [`LoopKind`] priority used when acquiring from [`LoopBudget`].
    pub fn loop_kind(focused_session: bool) -> LoopKind {
        if focused_session {
            LoopKind::OrbitFocusedSession
        } else {
            LoopKind::AgentAvatar
        }
    }
}

fn provider_fallback_initials(name: &str) -> String {
    let mut words = name
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty());
    match (words.next(), words.next()) {
        (Some(first), Some(second)) => {
            let mut result = String::new();
            if let Some(ch) = first.chars().next() {
                result.extend(ch.to_uppercase());
            }
            if let Some(ch) = second.chars().next() {
                result.extend(ch.to_uppercase());
            }
            result
        }
        (Some(only), None) => only.chars().take(2).flat_map(char::to_uppercase).collect(),
        _ => "A".to_string(),
    }
}

fn paint_orbit_ring(
    window: &mut Window,
    center: gpui::Point<Pixels>,
    radius: Pixels,
    color: Hsla,
    dashed: bool,
) {
    if dashed {
        let dash_count = 12;
        for dash in 0..dash_count {
            let start = (dash as f32 / dash_count as f32) * TAU;
            let end = start + (0.5 / dash_count as f32) * TAU;
            let mut segment = PathBuilder::stroke(px(1.0));
            for step in 0..=4 {
                let angle = start + (end - start) * (step as f32 / 4.0);
                let vertex = point(
                    center.x + radius * angle.cos(),
                    center.y + radius * angle.sin(),
                );
                if step == 0 {
                    segment.move_to(vertex);
                } else {
                    segment.line_to(vertex);
                }
            }
            if let Ok(path) = segment.build() {
                window.paint_path(path, color);
            }
        }
        return;
    }

    let segments = 48;
    let mut ring = PathBuilder::stroke(px(1.0));
    for step in 0..=segments {
        let angle = (step as f32 / segments as f32) * TAU;
        let vertex = point(
            center.x + radius * angle.cos(),
            center.y + radius * angle.sin(),
        );
        if step == 0 {
            ring.move_to(vertex);
        } else {
            ring.line_to(vertex);
        }
    }
    ring.close();
    if let Ok(path) = ring.build() {
        window.paint_path(path, color);
    }
}

fn paint_dot(window: &mut Window, center: gpui::Point<Pixels>, radius: Pixels, color: Hsla) {
    let segments = 16;
    let mut builder = PathBuilder::fill();
    for step in 0..=segments {
        let angle = (step as f32 / segments as f32) * TAU;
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
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

impl RenderOnce for AgentAvatar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (satellite_angle, reduced_static_orbit) = orbit_satellite(
            &self.id,
            self.state,
            self.focused_session,
            self.orbit_angle_override,
            window,
            cx,
        );

        let theme = cx.theme();
        let moon = theme.moon();
        let colors = theme.colors();
        let status = theme.status();
        let high_contrast = theme.moon_tokens().high_contrast;
        let border_width = theme.moon_tokens().border_width;

        let disc_size = self.size.pixels();
        let shows_orbit_ring = self.size.shows_orbit_path()
            && matches!(
                self.state,
                AgentAvatarState::Running
                    | AgentAvatarState::Thinking
                    | AgentAvatarState::NeedsYou
                    | AgentAvatarState::Paused
            );
        let orbit_padding = if shows_orbit_ring || satellite_angle.is_some() {
            px(4.0)
        } else {
            px(0.0)
        };
        let outer_size = disc_size + orbit_padding * 2.0;

        let disc_border_color = match self.state {
            AgentAvatarState::Running | AgentAvatarState::Thinking | AgentAvatarState::NeedsYou => {
                moon.accent_agent
                    .opacity(if high_contrast { 1.0 } else { 0.55 })
            }
            AgentAvatarState::Error => status.error,
            AgentAvatarState::Done => {
                status
                    .success
                    .opacity(if high_contrast { 1.0 } else { 0.65 })
            }
            AgentAvatarState::Idle | AgentAvatarState::Paused => {
                if high_contrast {
                    moon.border_control
                } else {
                    colors.border_variant
                }
            }
        };

        // 07 §16: Monochrome glyph colored by status, never brand color.
        let glyph_color = match self.state {
            AgentAvatarState::Running | AgentAvatarState::Thinking | AgentAvatarState::NeedsYou => {
                moon.accent_agent_text
            }
            AgentAvatarState::Error => status.error,
            AgentAvatarState::Paused => colors.text_muted,
            AgentAvatarState::Idle | AgentAvatarState::Done => colors.text,
        };

        let glyph_px: f32 = self.size.glyph_pixels().into();
        let glyph_content = if let Some(icon) = self.provider_icon {
            Icon::new(icon)
                .size(IconSize::Custom(rems_from_px(glyph_px)))
                .color(Color::Custom(glyph_color))
                .into_any_element()
        } else {
            let initials = provider_fallback_initials(self.name.as_ref());
            let font_px = (glyph_px * 0.72).clamp(8.5, 16.0);
            Label::new(initials)
                .size(LabelSize::Custom(rems_from_px(font_px)))
                .weight(FontWeight::SEMIBOLD)
                .line_height_style(LineHeightStyle::UiLabel)
                .color(Color::Custom(glyph_color))
                .into_any_element()
        };

        let harvest = moon.accent_agent;
        let path_alpha = if reduced_static_orbit { 0.35 } else { 0.20 };
        let path_color = if self.state == AgentAvatarState::Paused {
            colors.text_muted.opacity(0.45)
        } else {
            harvest.opacity(path_alpha)
        };
        let is_dashed = self.state == AgentAvatarState::Paused;
        let is_needs_you = self.state == AgentAvatarState::NeedsYou;
        let satellite_radius = if is_needs_you {
            px(3.0) // 6px diameter solid Harvest dot (07 §1.3)
        } else if !self.size.shows_orbit_path() {
            px(1.5) // 3px inline satellite
        } else {
            px(2.0) // 4px standard satellite
        };
        let show_glow = !high_contrast && !is_needs_you;
        let corner_glyph = self.state.corner_glyph();
        let badge_bg = colors.surface_background;
        let aria_label = avatar_accessibility_label(&self.name, self.state);

        let disc = h_flex()
            .size(disc_size)
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .bg(moon.surface_elevated)
            .border(border_width)
            .border_color(disc_border_color)
            .when(!high_contrast, |this| {
                this.shadow(vec![BoxShadow {
                    color: moon.accent_agent.opacity(0.18),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(0.),
                    spread_radius: px(0.),
                    inset: true,
                }])
            })
            .child(glyph_content);

        div()
            .id(self.id)
            .role(Role::Image)
            .aria_label(aria_label)
            .relative()
            .flex_none()
            .size(outer_size)
            .flex()
            .items_center()
            .justify_center()
            .when_some(self.tooltip, |this, tooltip| {
                this.tooltip(move |window, cx| tooltip(window, cx))
            })
            .when(shows_orbit_ring || satellite_angle.is_some(), |this| {
                this.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let center = bounds.center();
                            let orbit_radius =
                                (disc_size * 0.5 + px(3.0)).min(bounds.size.width * 0.5 - px(1.5));

                            if shows_orbit_ring {
                                paint_orbit_ring(
                                    window,
                                    center,
                                    orbit_radius,
                                    path_color,
                                    is_dashed,
                                );
                            }

                            if let Some(angle) = satellite_angle {
                                let sat_center = point(
                                    center.x + orbit_radius * angle.cos(),
                                    center.y + orbit_radius * angle.sin(),
                                );
                                if show_glow {
                                    paint_dot(
                                        window,
                                        sat_center,
                                        satellite_radius + px(2.0),
                                        harvest.opacity(0.40),
                                    );
                                }
                                paint_dot(window, sat_center, satellite_radius, harvest);
                            }
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
            })
            .child(disc)
            .when_some(corner_glyph, |this, glyph_kind| {
                let badge_px = if disc_size <= px(20.0) {
                    px(10.0)
                } else {
                    px(12.0)
                };
                this.child(
                    h_flex()
                        .absolute()
                        .bottom(px(-2.0))
                        .right(px(-2.0))
                        .size(badge_px + px(2.0))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(badge_bg)
                        .child(StatusGlyph::new(glyph_kind).size(badge_px)),
                )
            })
    }
}

impl Component for AgentAvatar {
    fn scope() -> ComponentScope {
        ComponentScope::Status
    }

    fn description() -> &'static str {
        AgentAvatar::DOCS
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        example_group(vec![single_example(
            "AgentAvatar States",
            h_flex()
                .gap_4()
                .items_center()
                .child(
                    AgentAvatar::new("preview_idle", "Claude Code")
                        .provider_icon(IconName::AgentClaude)
                        .state(AgentAvatarState::Idle),
                )
                .child(
                    AgentAvatar::new("preview_running", "Claude Code")
                        .provider_icon(IconName::AgentClaude)
                        .state(AgentAvatarState::Running)
                        .orbit_angle(-FRAC_PI_2 + 0.8),
                )
                .child(
                    AgentAvatar::new("preview_needs_you", "Codex")
                        .provider_icon(IconName::AgentCodex)
                        .state(AgentAvatarState::NeedsYou),
                )
                .child(
                    AgentAvatar::new("preview_done", "Antigravity")
                        .provider_icon(IconName::AgentAntigravity)
                        .state(AgentAvatarState::Done),
                )
                .child(
                    AgentAvatar::new("preview_error", "OpenCode")
                        .provider_icon(IconName::AgentOpencode)
                        .state(AgentAvatarState::Error),
                )
                .into_any_element(),
        )])
        .into_any_element()
    }
}

/// "Claude Code, working" / "Codex, needs your decision" (AgentAvatar card README).
pub fn avatar_accessibility_label(name: &str, state: AgentAvatarState) -> SharedString {
    format!("{name}, {}", state.a11y_state_label()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_labels_read_like_the_card() {
        assert_eq!(
            avatar_accessibility_label("Claude Code", AgentAvatarState::Running),
            "Claude Code, working"
        );
        assert_eq!(
            avatar_accessibility_label("Codex", AgentAvatarState::NeedsYou),
            "Codex, needs your decision"
        );
    }

    #[test]
    fn agent_avatar_sizes_and_states_follow_spec() {
        assert_eq!(AgentAvatarSize::Inline16.pixels(), px(16.0));
        assert!(!AgentAvatarSize::Inline16.shows_orbit_path());
        assert!(AgentAvatarSize::List20.shows_orbit_path());
        assert_eq!(AgentAvatarSize::Card48.pixels(), px(48.0));

        // 07 §16: glyph is 56% of badge diameter.
        let expected_24 = 24.0 * 0.56;
        let actual_24: f32 = AgentAvatarSize::Transcript24.glyph_pixels().into();
        assert!((actual_24 - expected_24).abs() < 0.01);

        // 08-review-round2 R4: Error avatar displays ⊗ (`StatusGlyphKind::Error`) badge.
        assert_eq!(
            AgentAvatarState::Error.corner_glyph(),
            Some(StatusGlyphKind::Error)
        );
        assert_eq!(
            AgentAvatarState::Done.corner_glyph(),
            Some(StatusGlyphKind::Success)
        );
        // NeedsYou parks at 12 o'clock and never uses a warning/exclamation corner badge.
        assert_eq!(AgentAvatarState::NeedsYou.corner_glyph(), None);
        assert!(AgentAvatar::loop_kind(true) == LoopKind::OrbitFocusedSession);
        assert!(AgentAvatar::loop_kind(false) == LoopKind::AgentAvatar);
    }

    #[test]
    fn fallback_initials_for_providers_without_embedded_svg() {
        assert_eq!(provider_fallback_initials("DeepSeek"), "DE");
        assert!(settle_angle(0.0, Duration::from_millis(0)).is_some());
        assert!(settle_angle(0.0, MoonDuration::SLOW).is_none());
        let mid = settle_angle(0.0, Duration::from_millis(200)).expect("mid settle");
        assert!(mid < 0.0 && mid > AGENT_AVATAR_NEEDS_YOU_ANGLE);
        assert_eq!(provider_fallback_initials("Grok"), "GR");
        assert_eq!(provider_fallback_initials("Claude Code"), "CC");
    }
}
