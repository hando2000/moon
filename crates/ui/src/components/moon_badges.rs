use gpui::{FontWeight, Hsla, Rgba, rgb};

use crate::prelude::*;

/// Semantic tone for [`StatusPill`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusTone {
    Success,
    Warning,
    Error,
    Accent,
    #[default]
    Muted,
}

/// Compact rounded pill displaying a semantic status label and optional leading icon.
#[derive(IntoElement)]
pub struct StatusPill {
    label: SharedString,
    tone: StatusTone,
    icon: Option<IconName>,
    label_size: LabelSize,
}

impl StatusPill {
    /// Creates a new [`StatusPill`] with [`StatusTone::Muted`] and [`LabelSize::XSmall`].
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            tone: StatusTone::Muted,
            icon: None,
            label_size: LabelSize::XSmall,
        }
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
}

impl RenderOnce for StatusPill {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let is_light = theme.appearance.is_light();
        let colors = theme.colors();
        let status = theme.status();

        let (base_fg, raw_bg, raw_border) = match self.tone {
            StatusTone::Success => (
                status.success,
                status.success_background,
                status.success_border,
            ),
            StatusTone::Warning => (
                status.warning,
                status.warning_background,
                status.warning_border,
            ),
            StatusTone::Error => (status.error, status.error_background, status.error_border),
            StatusTone::Accent => (
                colors.text_accent,
                status.info_background,
                status.info_border,
            ),
            StatusTone::Muted => (
                colors.text_muted,
                colors.element_background,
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

        h_flex()
            .flex_none()
            .items_center()
            .gap_1()
            .rounded_full()
            .px_2()
            .py_0p5()
            .border_1()
            .border_color(border_color)
            .bg(bg_color)
            .when_some(self.icon, |this, icon| {
                this.child(
                    Icon::new(icon)
                        .size(IconSize::XSmall)
                        .color(Color::Custom(fg_color)),
                )
            })
            .child(
                Label::new(self.label)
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
}
