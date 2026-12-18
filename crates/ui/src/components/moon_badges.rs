use std::f32::consts::PI;

use gpui::{FontWeight, Hsla, PathBuilder, Rgba, Role, canvas, point, rgb};

use crate::{PhaseLoader, PhaseLoaderVariant, prelude::*};

/// Canonical non-color-only status glyph shapes enforcing BR-23 and 07 §1.3–1.4.
///
/// Warnings and sign-in prompts always use a triangle (`▲`), agent needs-you uses a
/// solid Harvest dot (never `!`), agent unreviewed uses a half-disc (`◐`), and errors use `⊗`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusGlyphKind {
    /// Hollow circle (new moon) — idle / pending / not checked.
    NewMoon,
    /// Solid circle (full moon) — ready / clean.
    FullMoon,
    /// Solid 6px Harvest dot — agent waiting for user ("Needs you", never `!`).
    AgentNeedsYou,
    /// Half-disc (`◐`) 8px Harvest — agent unreviewed file marker (07 §1.4).
    AgentUnreviewed,
    /// Half-disc (`◐`) Harvest paired with warning triangle (`▲`) — conflicted file (BR-23).
    AgentConflicted,
    /// Solid 6px `text.primary` @70% dot — unsaved file marker (07 §1.4).
    Unsaved,
    /// Warning triangle (`▲`) in `status.warning` — warnings & sign-in required (BR-23).
    WarningTriangle,
    /// Error circle-cross (`⊗`) in `status.error`.
    Error,
    /// Success checkmark (`✓`) in `status.success`.
    Success,
    /// Denied / cancelled circle-slash (`⊘`) in `text.disabled`.
    Denied,
    /// Offline / disconnected indicator in `text.disabled`.
    Offline,
}

impl StatusGlyphKind {
    /// Returns `true` when this glyph renders a BR-23 warning triangle (`▲`).
    pub fn is_warning_triangle(self) -> bool {
        matches!(self, Self::WarningTriangle | Self::AgentConflicted)
    }

    /// Returns `true` when this glyph represents an agent-owned Harvest indicator.
    pub fn is_agent_harvest(self) -> bool {
        matches!(
            self,
            Self::AgentNeedsYou | Self::AgentUnreviewed | Self::AgentConflicted
        )
    }
}

/// Standalone BR-23 status glyph element using shape + color tokens.
#[derive(IntoElement)]
pub struct StatusGlyph {
    kind: StatusGlyphKind,
    size: Option<Pixels>,
    color_override: Option<Hsla>,
}

impl StatusGlyph {
    /// Creates a new [`StatusGlyph`] for the given canonical shape kind.
    pub fn new(kind: StatusGlyphKind) -> Self {
        Self {
            kind,
            size: None,
            color_override: None,
        }
    }

    /// Overrides the glyph size in pixels.
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = Some(size);
        self
    }

    /// Overrides the default semantic color for the glyph.
    pub fn color(mut self, color: Hsla) -> Self {
        self.color_override = Some(color);
        self
    }

    /// Returns the default pixel size for this glyph kind per 07 §1.3–1.4.
    pub fn default_size(kind: StatusGlyphKind) -> Pixels {
        match kind {
            StatusGlyphKind::AgentNeedsYou | StatusGlyphKind::Unsaved => px(6.0),
            StatusGlyphKind::NewMoon
            | StatusGlyphKind::FullMoon
            | StatusGlyphKind::AgentUnreviewed
            | StatusGlyphKind::AgentConflicted => px(8.0),
            StatusGlyphKind::WarningTriangle
            | StatusGlyphKind::Error
            | StatusGlyphKind::Success
            | StatusGlyphKind::Denied
            | StatusGlyphKind::Offline => px(12.0),
        }
    }
}

fn paint_circle(
    window: &mut Window,
    center: gpui::Point<Pixels>,
    radius: Pixels,
    color: Hsla,
    stroke_width: Option<Pixels>,
) {
    let segments = 24;
    let mut builder = match stroke_width {
        Some(width) => PathBuilder::stroke(width),
        None => PathBuilder::fill(),
    };
    for step in 0..=segments {
        let angle = (step as f32 / segments as f32) * 2.0 * PI;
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

fn paint_half_disc(window: &mut Window, center: gpui::Point<Pixels>, radius: Pixels, color: Hsla) {
    paint_circle(window, center, radius, color.opacity(0.28), Some(px(1.0)));
    let segments = 16;
    let mut builder = PathBuilder::fill();
    for step in 0..=segments {
        let phi = (step as f32 / segments as f32) * PI;
        let vertex = point(center.x - radius * phi.sin(), center.y - radius * phi.cos());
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

fn paint_triangle(
    window: &mut Window,
    center: gpui::Point<Pixels>,
    size: Pixels,
    color: Hsla,
) {
    let half_base = size * 0.5;
    let top_offset = size * 0.44;
    let bottom_offset = size * 0.42;
    let mut builder = PathBuilder::fill();
    builder.move_to(point(center.x, center.y - top_offset));
    builder.line_to(point(center.x + half_base, center.y + bottom_offset));
    builder.line_to(point(center.x - half_base, center.y + bottom_offset));
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

impl RenderOnce for StatusGlyph {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let size = self.size.unwrap_or_else(|| Self::default_size(self.kind));

        match self.kind {
            StatusGlyphKind::WarningTriangle => {
                let color = self.color_override.unwrap_or(theme.status().warning);
                if size <= px(10.0) {
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            paint_triangle(window, bounds.center(), size, color);
                        },
                    )
                    .flex_none()
                    .size(size)
                    .into_any_element()
                } else {
                    Icon::new(IconName::Warning)
                        .size(IconSize::Custom(rems_from_px(size / px(1.0))))
                        .color(Color::Custom(color))
                        .into_any_element()
                }
            }
            StatusGlyphKind::Error => {
                let color = self.color_override.unwrap_or(theme.status().error);
                Icon::new(IconName::XCircle)
                    .size(IconSize::Custom(rems_from_px(size / px(1.0))))
                    .color(Color::Custom(color))
                    .into_any_element()
            }
            StatusGlyphKind::Success => {
                let color = self.color_override.unwrap_or(theme.status().success);
                Icon::new(IconName::Check)
                    .size(IconSize::Custom(rems_from_px(size / px(1.0))))
                    .color(Color::Custom(color))
                    .into_any_element()
            }
            StatusGlyphKind::Offline => {
                let color = self.color_override.unwrap_or(theme.colors().text_disabled);
                Icon::new(IconName::Disconnected)
                    .size(IconSize::Custom(rems_from_px(size / px(1.0))))
                    .color(Color::Custom(color))
                    .into_any_element()
            }
            StatusGlyphKind::Denied => {
                let color = self.color_override.unwrap_or(theme.colors().text_disabled);
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let center = bounds.center();
                        let radius = (bounds.size.width.min(bounds.size.height) * 0.42).max(px(2.0));
                        paint_circle(window, center, radius, color, Some(px(1.25)));
                        let offset = radius * 0.7;
                        let mut slash = PathBuilder::stroke(px(1.25));
                        slash.move_to(point(center.x - offset, center.y + offset));
                        slash.line_to(point(center.x + offset, center.y - offset));
                        if let Ok(path) = slash.build() {
                            window.paint_path(path, color);
                        }
                    },
                )
                .flex_none()
                .size(size)
                .into_any_element()
            }
            StatusGlyphKind::NewMoon => {
                let color = self.color_override.unwrap_or(theme.colors().text_muted);
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let radius = (bounds.size.width.min(bounds.size.height) * 0.42).max(px(2.0));
                        paint_circle(window, bounds.center(), radius, color, Some(px(1.25)));
                    },
                )
                .flex_none()
                .size(size)
                .into_any_element()
            }
            StatusGlyphKind::FullMoon => {
                let color = self.color_override.unwrap_or(theme.status().success);
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let radius = (bounds.size.width.min(bounds.size.height) * 0.45).max(px(2.0));
                        paint_circle(window, bounds.center(), radius, color, None);
                    },
                )
                .flex_none()
                .size(size)
                .into_any_element()
            }
            StatusGlyphKind::AgentNeedsYou => {
                let color = self.color_override.unwrap_or(theme.moon().accent_agent);
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let radius = (bounds.size.width.min(bounds.size.height) * 0.5).max(px(2.0));
                        paint_circle(window, bounds.center(), radius, color, None);
                    },
                )
                .flex_none()
                .size(size)
                .into_any_element()
            }
            StatusGlyphKind::Unsaved => {
                let color = self
                    .color_override
                    .unwrap_or_else(|| theme.colors().text.opacity(0.70));
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let radius = (bounds.size.width.min(bounds.size.height) * 0.5).max(px(2.0));
                        paint_circle(window, bounds.center(), radius, color, None);
                    },
                )
                .flex_none()
                .size(size)
                .into_any_element()
            }
            StatusGlyphKind::AgentUnreviewed => {
                let color = self.color_override.unwrap_or(theme.moon().accent_agent);
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let radius = (bounds.size.width.min(bounds.size.height) * 0.45).max(px(2.5));
                        paint_half_disc(window, bounds.center(), radius, color);
                    },
                )
                .flex_none()
                .size(size)
                .into_any_element()
            }
            StatusGlyphKind::AgentConflicted => {
                let harvest = self.color_override.unwrap_or(theme.moon().accent_agent);
                let warning = theme.status().warning;
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(3.0))
                    .child(StatusGlyph::new(StatusGlyphKind::AgentUnreviewed).size(size).color(harvest))
                    .child(StatusGlyph::new(StatusGlyphKind::WarningTriangle).size(size).color(warning))
                    .into_any_element()
            }
        }
    }
}

/// Real domain status variants for [`StatusPill`] (05 A-20 & BR-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoonStatus {
    Idle,
    Checking,
    Ready,
    Running,
    NeedsYou,
    Warning,
    NeedsSignIn,
    Error,
    Offline,
}

impl MoonStatus {
    /// Returns the default label from 05 A-20 / `copy.csv`.
    pub fn default_label(self) -> SharedString {
        match self {
            Self::Idle => "Not checked".into(),
            Self::Checking => "Checking…".into(),
            Self::Ready => "Ready".into(),
            Self::Running => "Running".into(),
            Self::NeedsYou => ui_text::text!(id = "agent.state.needs_you", "Needs you"),
            Self::Warning => "Warning".into(),
            Self::NeedsSignIn => ui_text::text!(id = "onboarding.agents.sign_in", "Sign in"),
            Self::Error => "Not installed".into(),
            Self::Offline => "Offline".into(),
        }
    }

    /// Returns the canonical BR-23 non-color glyph shape for this status.
    pub fn glyph_kind(self) -> StatusGlyphKind {
        match self {
            Self::Idle | Self::Checking => StatusGlyphKind::NewMoon,
            Self::Ready => StatusGlyphKind::FullMoon,
            Self::Running | Self::NeedsYou => StatusGlyphKind::AgentNeedsYou,
            Self::Warning | Self::NeedsSignIn => StatusGlyphKind::WarningTriangle,
            Self::Error => StatusGlyphKind::Error,
            Self::Offline => StatusGlyphKind::Offline,
        }
    }

    /// Returns `true` when this status displays a warning triangle (`▲`, BR-23).
    pub fn uses_warning_triangle(self) -> bool {
        self.glyph_kind().is_warning_triangle()
    }

    /// Returns `true` when this status uses the Harvest agent light source.
    pub fn is_agent_owned(self) -> bool {
        matches!(self, Self::Running | Self::NeedsYou)
    }
}

/// Semantic tone for [`StatusPill`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusTone {
    Success,
    Warning,
    Error,
    Accent,
    Agent,
    #[default]
    Muted,
}

/// Compact rounded pill displaying a semantic status label and leading status glyph.
#[derive(IntoElement)]
pub struct StatusPill {
    label: SharedString,
    detail: Option<SharedString>,
    tone: StatusTone,
    status: Option<MoonStatus>,
    icon: Option<IconName>,
    label_size: LabelSize,
    static_phase: Option<f32>,
}

impl StatusPill {
    /// Creates a new [`StatusPill`] with [`StatusTone::Muted`] and [`LabelSize::XSmall`].
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            detail: None,
            tone: StatusTone::Muted,
            status: None,
            icon: None,
            label_size: LabelSize::XSmall,
            static_phase: None,
        }
    }

    /// Creates a [`StatusPill`] bound to a real [`MoonStatus`] with canonical BR-23 glyph and tone.
    pub fn from_status(status: MoonStatus) -> Self {
        let tone = match status {
            MoonStatus::Idle | MoonStatus::Checking | MoonStatus::Offline => StatusTone::Muted,
            MoonStatus::Ready => StatusTone::Success,
            MoonStatus::Running | MoonStatus::NeedsYou => StatusTone::Agent,
            MoonStatus::Warning | MoonStatus::NeedsSignIn => StatusTone::Warning,
            MoonStatus::Error => StatusTone::Error,
        };
        Self {
            label: status.default_label(),
            detail: None,
            tone,
            status: Some(status),
            icon: None,
            label_size: LabelSize::XSmall,
            static_phase: None,
        }
    }

    /// Overrides the pill's text label.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self
    }

    /// Appends a secondary detail segment after `·` (e.g. `"2m"` -> `"Running · 2m"`).
    pub fn detail(mut self, detail: impl Into<Option<SharedString>>) -> Self {
        self.detail = detail.into();
        self
    }

    /// Sets the semantic tone of the pill.
    pub fn tone(mut self, tone: StatusTone) -> Self {
        self.tone = tone;
        self
    }

    /// Sets an optional leading icon.
    pub fn icon(mut self, icon: impl Into<Option<IconName>>) -> Self {
        self.icon = icon.into();
        self
    }

    /// Sets the label size (typically [`LabelSize::XSmall`] or [`LabelSize::Small`]).
    pub fn label_size(mut self, size: LabelSize) -> Self {
        self.label_size = size;
        self
    }

    /// Fixes the animated phase fraction for deterministic snapshots on `Checking`/`Running` pills.
    pub fn static_phase(mut self, phase: f32) -> Self {
        self.static_phase = Some(phase);
        self
    }
}

impl RenderOnce for StatusPill {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let is_light = theme.appearance.is_light();
        let colors = theme.colors();
        let status_colors = theme.status();
        let moon = theme.moon();
        let border_width = theme.moon_tokens().border_width;

        let (base_fg, raw_bg, raw_border) = match self.tone {
            StatusTone::Success => (
                status_colors.success,
                status_colors.success_background,
                status_colors.success_border,
            ),
            StatusTone::Warning => (
                status_colors.warning,
                status_colors.warning_background,
                status_colors.warning_border,
            ),
            StatusTone::Error => (
                status_colors.error,
                status_colors.error_background,
                status_colors.error_border,
            ),
            StatusTone::Accent => (
                moon.accent_human_text,
                moon.accent_human_subtle,
                moon.accent_human.opacity(0.35),
            ),
            StatusTone::Agent => (
                moon.accent_agent_text,
                moon.accent_agent_subtle,
                moon.accent_agent.opacity(0.35),
            ),
            StatusTone::Muted => (
                colors.text_muted,
                colors.element_hover,
                colors.border_variant,
            ),
        };

        let (bg_color, border_color) = if self.tone == StatusTone::Muted {
            (raw_bg, raw_border)
        } else {
            tinted_surface_colors(base_fg, raw_bg, raw_border, is_light)
        };

        let effective_bg = colors.surface_background.blend(bg_color);
        let fg_color = accessible_foreground(base_fg, effective_bg, is_light);

        let leading_glyph: Option<AnyElement> = if let Some(icon) = self.icon {
            Some(
                Icon::new(icon)
                    .size(IconSize::XSmall)
                    .color(Color::Custom(fg_color))
                    .into_any_element(),
            )
        } else if let Some(moon_status) = self.status {
            match moon_status {
                MoonStatus::Checking => {
                    let mut loader = PhaseLoader::new(SharedString::from(format!(
                        "status-pill-checking-{}",
                        self.label
                    )))
                        .size(px(12.0))
                        .variant(PhaseLoaderVariant::Custom(fg_color));
                    if let Some(phase) = self.static_phase {
                        loader = loader.phase_override(phase);
                    }
                    Some(loader.into_any_element())
                }
                MoonStatus::Running => {
                    let mut loader = PhaseLoader::new(SharedString::from(format!(
                        "status-pill-running-{}",
                        self.label
                    )))
                        .size(px(12.0))
                        .variant(PhaseLoaderVariant::Agent);
                    if let Some(phase) = self.static_phase {
                        loader = loader.phase_override(phase);
                    }
                    Some(loader.into_any_element())
                }
                other => Some(
                    StatusGlyph::new(other.glyph_kind())
                        .color(fg_color)
                        .into_any_element(),
                ),
            }
        } else if self.tone == StatusTone::Warning {
            // BR-23: Warning pills never rely on color alone; default to ▲ triangle.
            Some(
                StatusGlyph::new(StatusGlyphKind::WarningTriangle)
                    .color(fg_color)
                    .into_any_element(),
            )
        } else {
            None
        };

        let display_label: SharedString = match self.detail {
            Some(detail) if !detail.is_empty() => format!("{} · {}", self.label, detail).into(),
            _ => self.label,
        };

        let pill_id: SharedString = format!("status-pill-{display_label}").into();
        h_flex()
            .id(pill_id)
            .role(Role::Status)
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .rounded_full()
            .px_2()
            .py_0p5()
            .border(border_width)
            .border_color(border_color)
            .bg(bg_color)
            .when_some(leading_glyph, |this, glyph| this.child(glyph))
            .child(
                Label::new(display_label)
                    .size(self.label_size)
                    .weight(FontWeight::MEDIUM)
                    .line_height_style(LineHeightStyle::UiLabel)
                    .color(Color::Custom(fg_color)),
            )
    }
}

/// Rounded-square avatar badge displaying an agent's brand icon (or uppercase initials fallback) in its brand color.
#[derive(IntoElement)]
pub struct AgentBadge {
    name: SharedString,
    initials: Option<SharedString>,
    icon: Option<IconName>,
    brand_rgb: Option<u32>,
    size: Pixels,
}

impl AgentBadge {
    /// Creates a new [`AgentBadge`] with a default `28px` square size.
    pub fn new(name: impl Into<SharedString>) -> Self {
        Self {
            name: name.into(),
            initials: None,
            icon: None,
            brand_rgb: None,
            size: px(28.),
        }
    }

    /// Overrides the computed initials with an explicit string (normalized to at most 2 uppercase characters).
    pub fn initials(mut self, initials: impl Into<Option<SharedString>>) -> Self {
        self.initials = initials.into();
        self
    }

    /// Sets a brand icon to render inside the badge instead of initials.
    pub fn icon(mut self, icon: impl Into<Option<IconName>>) -> Self {
        self.icon = icon.into();
        self
    }

    /// Sets the brand color as a `0xRRGGBB` integer, falling back to the theme accent color when `None`.
    pub fn brand_rgb(mut self, brand_rgb: impl Into<Option<u32>>) -> Self {
        self.brand_rgb = brand_rgb.into();
        self
    }

    /// Sets the square width and height of the badge.
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }
}

impl RenderOnce for AgentBadge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let is_light = theme.appearance.is_light();
        let colors = theme.colors();

        let brand: Hsla = self
            .brand_rgb
            .map(|hex| rgb(hex).into())
            .unwrap_or(colors.text_accent);

        let bg_color = brand.opacity(if is_light { 0.12 } else { 0.16 });
        let mut border_color = brand.opacity(if is_light { 0.34 } else { 0.38 });
        if is_light {
            border_color.l = border_color.l.min(0.55);
        } else {
            border_color.l = border_color.l.max(0.45);
        }

        let effective_bg = colors.surface_background.blend(bg_color);
        let fg_color = accessible_foreground(brand, effective_bg, is_light);

        let badge_content = if let Some(icon) = self.icon {
            let icon_px = ((self.size / px(1.)) * 0.56).clamp(11., 24.);
            Icon::new(icon)
                .size(IconSize::Custom(rems_from_px(icon_px)))
                .color(Color::Custom(fg_color))
                .into_any_element()
        } else {
            let initials = resolve_initials(self.name.as_ref(), self.initials.as_deref());
            let label_size = if self.size <= px(22.) {
                LabelSize::XSmall
            } else if self.size >= px(34.) {
                LabelSize::Small
            } else {
                LabelSize::Custom(rems_from_px(((self.size / px(1.)) * 0.4).clamp(9., 16.)))
            };
            Label::new(initials)
                .size(label_size)
                .weight(FontWeight::SEMIBOLD)
                .line_height_style(LineHeightStyle::UiLabel)
                .color(Color::Custom(fg_color))
                .into_any_element()
        };

        h_flex()
            .flex_none()
            .size(self.size)
            .items_center()
            .justify_center()
            .rounded_md()
            .border_1()
            .border_color(border_color)
            .bg(bg_color)
            .child(badge_content)
    }
}

fn tinted_surface_colors(base: Hsla, bg: Hsla, border: Hsla, is_light: bool) -> (Hsla, Hsla) {
    // Some fallback themes define status backgrounds as opaque colors identical to the foreground.
    let tint_bg = if bg.a < 0.99 {
        bg
    } else {
        base.opacity(if is_light { 0.10 } else { 0.14 })
    };
    let tint_border = if border.a < 0.99 {
        border
    } else {
        base.opacity(0.32)
    };
    (tint_bg, tint_border)
}

fn srgb_channel_to_linear(channel: f32) -> f32 {
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(color: Hsla) -> f32 {
    let rgba = Rgba::from(color);
    0.2126 * srgb_channel_to_linear(rgba.r)
        + 0.7152 * srgb_channel_to_linear(rgba.g)
        + 0.0722 * srgb_channel_to_linear(rgba.b)
}

fn contrast_ratio(first: Hsla, second: Hsla) -> f32 {
    let lum_first = relative_luminance(first);
    let lum_second = relative_luminance(second);
    let (lighter, darker) = if lum_first >= lum_second {
        (lum_first, lum_second)
    } else {
        (lum_second, lum_first)
    };
    (lighter + 0.05) / (darker + 0.05)
}

fn accessible_foreground(color: Hsla, effective_background: Hsla, is_light: bool) -> Hsla {
    const MIN_CONTRAST: f32 = 4.6;

    let mut opaque = color;
    opaque.a = 1.0;
    if contrast_ratio(opaque, effective_background) >= MIN_CONTRAST {
        return opaque;
    }

    let mut low = if is_light { 0.0 } else { opaque.l };
    let mut high = if is_light { opaque.l } else { 1.0 };
    let mut best = opaque;

    for _ in 0..20 {
        let mid = (low + high) * 0.5;
        let mut candidate = opaque;
        candidate.l = mid;
        if contrast_ratio(candidate, effective_background) >= MIN_CONTRAST {
            best = candidate;
            if is_light {
                low = mid;
            } else {
                high = mid;
            }
        } else if is_light {
            high = mid;
        } else {
            low = mid;
        }
    }

    best
}

fn resolve_initials(name: &str, explicit_initials: Option<&str>) -> String {
    if let Some(explicit) = explicit_initials {
        let normalized: String = explicit
            .trim()
            .chars()
            .filter(|character| !character.is_whitespace())
            .take(2)
            .flat_map(char::to_uppercase)
            .collect();
        if !normalized.is_empty() {
            return normalized;
        }
    }

    compute_initials(name)
}

fn compute_initials(name: &str) -> String {
    let mut tokens = name
        .split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty());

    let Some(first_token) = tokens.next() else {
        let fallback: String = name
            .trim()
            .chars()
            .take(2)
            .flat_map(char::to_uppercase)
            .collect();
        return if fallback.is_empty() {
            "?".to_string()
        } else {
            fallback
        };
    };

    if let Some(second_token) = tokens.next() {
        let mut initials = String::new();
        if let Some(first_char) = first_token.chars().next() {
            initials.extend(first_char.to_uppercase());
        }
        if let Some(second_char) = second_token.chars().next() {
            initials.extend(second_char.to_uppercase());
        }
        initials
    } else {
        first_token
            .chars()
            .take(2)
            .flat_map(char::to_uppercase)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_initials_cleanly() {
        assert_eq!(compute_initials("Claude Code"), "CC");
        assert_eq!(compute_initials("Claude"), "CL");
        assert_eq!(compute_initials("gpt-4o"), "G4");
        assert_eq!(compute_initials("a"), "A");
        assert_eq!(compute_initials("   "), "?");
        assert_eq!(resolve_initials("Claude Code", Some("ai")), "AI");
        assert_eq!(resolve_initials("Claude Code", Some("  ")), "CC");
    }

    #[test]
    fn enforces_accessible_contrast_on_light_and_dark_surfaces() {
        let light_surface: Hsla = rgb(0xF1F0EC).into();
        let dark_surface: Hsla = rgb(0x15171D).into();

        let bright_yellow: Hsla = rgb(0xFFD60A).into();
        let dark_navy: Hsla = rgb(0x1E293B).into();

        let light_bg = light_surface.blend(bright_yellow.opacity(0.12));
        let light_fg = accessible_foreground(bright_yellow, light_bg, true);
        assert!(contrast_ratio(light_fg, light_bg) >= 4.5);

        let dark_bg = dark_surface.blend(dark_navy.opacity(0.16));
        let dark_fg = accessible_foreground(dark_navy, dark_bg, false);
        assert!(contrast_ratio(dark_fg, dark_bg) >= 4.5);
    }

    #[test]
    fn br23_warning_and_sign_in_use_triangle_distinct_from_agent_needs_you() {
        assert!(MoonStatus::Warning.uses_warning_triangle());
        assert!(MoonStatus::NeedsSignIn.uses_warning_triangle());
        assert_eq!(MoonStatus::NeedsSignIn.default_label(), "Sign in");

        assert!(!MoonStatus::NeedsYou.uses_warning_triangle());
        assert!(MoonStatus::NeedsYou.is_agent_owned());
        assert_eq!(MoonStatus::NeedsYou.glyph_kind(), StatusGlyphKind::AgentNeedsYou);
        assert_eq!(MoonStatus::NeedsYou.default_label(), "Needs you");
        assert!(!MoonStatus::NeedsYou.default_label().contains('!'));

        assert_eq!(MoonStatus::Error.glyph_kind(), StatusGlyphKind::Error);
        assert_eq!(StatusGlyph::default_size(StatusGlyphKind::AgentNeedsYou), px(6.0));
        assert_eq!(StatusGlyph::default_size(StatusGlyphKind::AgentUnreviewed), px(8.0));
        assert!(StatusGlyphKind::AgentConflicted.is_warning_triangle());
        assert!(StatusGlyphKind::AgentConflicted.is_agent_harvest());
    }
}
