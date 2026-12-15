use gpui::{BoxShadow, Hsla, Pixels, Point, px, rgb, rgba};
use refineable::Refineable;
use smallvec::SmallVec;

use crate::{Appearance, StatusColors, ThemeColors, try_parse_color};

/// Moon-specific theme colors (two light sources: Selene for human, Harvest for agent).
#[derive(Refineable, Clone, Debug, PartialEq)]
#[refineable(Debug, serde::Deserialize)]
pub struct MoonColors {
    /// Primary human accent color (Selene).
    pub accent_human: Hsla,
    /// Hover color for primary human accent.
    pub accent_human_hover: Hsla,
    /// Accessible text color for human accent.
    pub accent_human_text: Hsla,
    /// Subtle tint fill for human accent.
    pub accent_human_subtle: Hsla,
    /// Pressed state color for human accent.
    pub accent_human_pressed: Hsla,
    /// Primary agent accent color (Harvest).
    pub accent_agent: Hsla,
    /// Hover color for agent accent.
    pub accent_agent_hover: Hsla,
    /// Accessible text color for agent accent.
    pub accent_agent_text: Hsla,
    /// Subtle tint fill for agent accent.
    pub accent_agent_subtle: Hsla,
    /// Glow color for agent status/highlights.
    pub accent_agent_glow: Hsla,
    /// Pressed state color for agent accent.
    pub accent_agent_pressed: Hsla,
    /// Foreground color on solid human accent fills.
    pub text_on_accent: Hsla,
    /// Foreground color on solid agent accent fills.
    pub text_on_agent: Hsla,
    /// Gutter rail color for pending agent diffs.
    pub diff_agent: Hsla,
    /// Background wash for pending agent diff hunks.
    pub diff_agent_bg: Hsla,
    /// Color for predictive AI ghost text.
    pub syntax_predictive: Hsla,
    /// Selection fill when a pane or list is unfocused.
    pub ghost_selected_inactive: Hsla,
    /// Rim focus glow color around focused panes or controls.
    pub focus_glow: Hsla,
    /// High-contrast border color for controls and Increase Contrast seams.
    pub border_control: Hsla,
    /// Recessed surface color below the app shell.
    pub surface_sunken: Hsla,
    /// Grounded panel surface color.
    pub surface_panel: Hsla,
    /// Elevated popover/menu surface color.
    pub surface_elevated: Hsla,
    /// Overlay backdrop surface color.
    pub surface_overlay: Hsla,
    /// Default modal scrim color.
    pub scrim_default: Hsla,
    /// Eclipse confirmation modal scrim color.
    pub scrim_eclipse: Hsla,
    /// Agent cursor color in the editor.
    pub agent_cursor: Hsla,
    /// Starting highlight color for top-edge rim lights.
    pub rim_light_start: Hsla,
    /// Ending transparent stop for top-edge rim lights.
    pub rim_light_end: Hsla,
    /// Bright edge color for the phase sweep terminator line.
    pub terminator_light: Hsla,
    /// Trailing stop for the phase sweep terminator line.
    pub terminator_dark: Hsla,
    /// Base shadow color used for elevation shadows.
    pub shadow_color: Hsla,
}

impl MoonColors {
    /// Returns the default Moon Nocturne palette.
    pub fn dark() -> Self {
        Self {
            accent_human: rgb(0x9fb4ff).into(),
            accent_human_hover: rgb(0xc9d6ff).into(),
            accent_human_text: rgb(0x9fb4ff).into(),
            accent_human_subtle: rgba(0x9fb4ff24).into(),
            accent_human_pressed: rgb(0x7c93f2).into(),
            accent_agent: rgb(0xf5c46b).into(),
            accent_agent_hover: rgb(0xffe2a8).into(),
            accent_agent_text: rgb(0xf5c46b).into(),
            accent_agent_subtle: rgba(0xf5c46b1f).into(),
            accent_agent_glow: rgba(0xf5c46b47).into(),
            accent_agent_pressed: rgb(0xe0a54a).into(),
            text_on_accent: rgb(0x07080d).into(),
            text_on_agent: rgb(0x07080d).into(),
            diff_agent: rgb(0xf5c46b).into(),
            diff_agent_bg: rgba(0xf5c46b14).into(),
            syntax_predictive: rgb(0xc4914a).into(),
            ghost_selected_inactive: rgba(0x9fb4ff14).into(),
            focus_glow: rgba(0x9fb4ff3d).into(),
            border_control: rgb(0x6c7490).into(),
            surface_sunken: rgb(0x07080d).into(),
            surface_panel: rgb(0x161a26).into(),
            surface_elevated: rgb(0x1e2333).into(),
            surface_overlay: rgba(0x07080db8).into(),
            scrim_default: rgba(0x07080d7a).into(),
            scrim_eclipse: rgba(0x07080db8).into(),
            agent_cursor: rgb(0xf5c46b).into(),
            rim_light_start: rgba(0xc9d6ff2e).into(),
            rim_light_end: rgba(0xc9d6ff00).into(),
            terminator_light: rgb(0xc9d6ff).into(),
            terminator_dark: rgba(0x9fb4ff00).into(),
            shadow_color: rgb(0x07080d).into(),
        }
    }

    /// Returns the default Moon Daymoon palette.
    pub fn light() -> Self {
        Self {
            accent_human: rgb(0x5468cf).into(),
            accent_human_hover: rgb(0x4555b0).into(),
            accent_human_text: rgb(0x4555b0).into(),
            accent_human_subtle: rgba(0x5468cf1f).into(),
            accent_human_pressed: rgb(0x4555b0).into(),
            accent_agent: rgb(0xad7426).into(),
            accent_agent_hover: rgb(0xe0a54a).into(),
            accent_agent_text: rgb(0x865a1b).into(),
            accent_agent_subtle: rgba(0xad74261a).into(),
            accent_agent_glow: rgba(0xe0a54a38).into(),
            accent_agent_pressed: rgb(0x865a1b).into(),
            text_on_accent: rgb(0xffffff).into(),
            text_on_agent: rgb(0x07080d).into(),
            diff_agent: rgb(0xad7426).into(),
            diff_agent_bg: rgba(0xad742614).into(),
            syntax_predictive: rgb(0x865a1b).into(),
            ghost_selected_inactive: rgba(0x5468cf12).into(),
            focus_glow: rgba(0x5468cf3d).into(),
            border_control: rgb(0x7a829c).into(),
            surface_sunken: rgb(0xe2e5ee).into(),
            surface_panel: rgb(0xeceef4).into(),
            surface_elevated: rgb(0xffffff).into(),
            surface_overlay: rgba(0x0b0d1447).into(),
            scrim_default: rgba(0x0b0d1430).into(),
            scrim_eclipse: rgba(0x0b0d1447).into(),
            agent_cursor: rgb(0xad7426).into(),
            rim_light_start: rgba(0xffffffe6).into(),
            rim_light_end: rgba(0xffffff00).into(),
            terminator_light: rgb(0x5468cf).into(),
            terminator_dark: rgba(0x5468cf00).into(),
            shadow_color: rgb(0x0b0d14).into(),
        }
    }
}

/// Elevation level styling combining box shadows and top-edge rim alpha.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Elevation {
    /// Box shadows rendered at this elevation level.
    pub shadows: SmallVec<[BoxShadow; 2]>,
    /// Opacity multiplier for top-edge rim light at this elevation level.
    pub rim_alpha: f32,
}

/// Theme-scoped non-color Moon layout and visual tokens.
#[derive(Clone, Debug, PartialEq)]
pub struct MoonTokens {
    /// Default border width for surfaces and seams (1px in Nocturne/Daymoon, 1.5px in Eclipse).
    pub border_width: Pixels,
    /// Six elevation levels (`e0..=e5`).
    pub elevation: [Elevation; 6],
    /// Blur radius for rim focus glow (0 in Eclipse).
    pub focus_glow_blur: Pixels,
    /// Whether high-contrast seam/border styling is active.
    pub high_contrast: bool,
}

impl Default for MoonTokens {
    fn default() -> Self {
        Self::default_for_appearance(Appearance::Dark)
    }
}

impl MoonTokens {
    /// Returns default [`MoonTokens`] for the given theme [`Appearance`].
    pub fn default_for_appearance(appearance: Appearance) -> Self {
        let rim_alphas = match appearance {
            Appearance::Light => [0.0, 0.9, 0.9, 0.95, 1.0, 1.0],
            Appearance::Dark => [0.0, 0.10, 0.14, 0.18, 0.22, 0.28],
        };
        let elevation = std::array::from_fn(|index| Elevation {
            shadows: SmallVec::new(),
            rim_alpha: rim_alphas[index],
        });
        Self {
            border_width: px(1.0),
            elevation,
            focus_glow_blur: px(8.0),
            high_contrast: false,
        }
    }
}

/// Parses a CSS-style `box-shadow` list (or `"none"`) into GPUI [`BoxShadow`] entries.
pub fn parse_css_box_shadows(value: &str) -> SmallVec<[BoxShadow; 2]> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return SmallVec::new();
    }

    let mut shadows = SmallVec::new();
    for segment in trimmed.split(',') {
        let parts: Vec<&str> = segment.split_whitespace().collect();
        let Some((offset_x, offset_y, blur, spread, color_token)) = (match parts.as_slice() {
            [x, y, blur, spread, color] => Some((*x, *y, *blur, *spread, *color)),
            [x, y, blur, color] => Some((*x, *y, *blur, "0px", *color)),
            _ => None,
        }) else {
            continue;
        };

        let (Some(x), Some(y), Some(blur), Some(spread), Ok(color)) = (
            parse_px_token(offset_x),
            parse_px_token(offset_y),
            parse_px_token(blur),
            parse_px_token(spread),
            try_parse_color(color_token),
        ) else {
            continue;
        };

        shadows.push(BoxShadow {
            color,
            offset: Point::new(x, y),
            blur_radius: blur,
            spread_radius: spread,
            inset: false,
        });
    }
    shadows
}

fn parse_px_token(token: &str) -> Option<Pixels> {
    let numeric = token.strip_suffix("px").unwrap_or(token);
    numeric.parse::<f32>().ok().map(px)
}

/// Fills missing [`MoonColorsRefinement`] fields from standard [`ThemeColors`] and [`StatusColors`]
/// so third-party themes inherit coherent Moon styling.
pub fn apply_moon_color_defaults(
    colors: &ThemeColors,
    status: &StatusColors,
    appearance: Appearance,
    refinement: &mut MoonColorsRefinement,
) {
    let human = colors.text_accent;
    let agent = status.warning;
    let on_human = if appearance.is_light() {
        rgb(0xffffff).into()
    } else {
        rgb(0x07080d).into()
    };
    let on_agent = rgb(0x07080d).into();

    refinement.accent_human.get_or_insert(human);
    refinement
        .accent_human_hover
        .get_or_insert(colors.link_text_hover);
    refinement.accent_human_text.get_or_insert(human);
    refinement
        .accent_human_subtle
        .get_or_insert(human.opacity(0.14));
    refinement.accent_human_pressed.get_or_insert(human);

    refinement.accent_agent.get_or_insert(agent);
    refinement.accent_agent_hover.get_or_insert(agent);
    refinement.accent_agent_text.get_or_insert(agent);
    refinement
        .accent_agent_subtle
        .get_or_insert(agent.opacity(0.12));
    refinement
        .accent_agent_glow
        .get_or_insert(agent.opacity(0.28));
    refinement.accent_agent_pressed.get_or_insert(agent);

    refinement.text_on_accent.get_or_insert(on_human);
    refinement.text_on_agent.get_or_insert(on_agent);

    refinement.diff_agent.get_or_insert(agent);
    refinement
        .diff_agent_bg
        .get_or_insert(agent.opacity(0.08));
    refinement
        .syntax_predictive
        .get_or_insert(status.predictive);
    refinement
        .ghost_selected_inactive
        .get_or_insert(colors.ghost_element_selected.opacity(0.5));
    refinement
        .focus_glow
        .get_or_insert(colors.border_focused.opacity(0.24));
    refinement.border_control.get_or_insert(colors.border);

    refinement
        .surface_sunken
        .get_or_insert(colors.editor_background);
    refinement
        .surface_panel
        .get_or_insert(colors.panel_background);
    refinement
        .surface_elevated
        .get_or_insert(colors.elevated_surface_background);
    refinement
        .surface_overlay
        .get_or_insert(colors.background.opacity(0.72));
    refinement
        .scrim_default
        .get_or_insert(colors.background.opacity(0.48));
    refinement
        .scrim_eclipse
        .get_or_insert(colors.background.opacity(0.72));
    refinement.agent_cursor.get_or_insert(agent);

    let rim_color = if appearance.is_light() {
        rgb(0xffffff).into()
    } else {
        colors.link_text_hover
    };
    refinement
        .rim_light_start
        .get_or_insert(rim_color.opacity(0.18));
    refinement
        .rim_light_end
        .get_or_insert(rim_color.opacity(0.0));
    refinement
        .terminator_light
        .get_or_insert(colors.link_text_hover);
    refinement
        .terminator_dark
        .get_or_insert(human.opacity(0.0));
    refinement.shadow_color.get_or_insert(rgb(0x07080d).into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fallback_themes::zed_default_dark;
    use refineable::Refineable;

    #[test]
    fn parse_css_box_shadows_handles_none_single_and_multi() {
        assert!(parse_css_box_shadows("none").is_empty());
        assert!(parse_css_box_shadows("   ").is_empty());

        let single = parse_css_box_shadows("0px 1px 2px 0px #07080d66");
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].offset, Point::new(px(0.0), px(1.0)));
        assert_eq!(single[0].blur_radius, px(2.0));
        assert_eq!(single[0].spread_radius, px(0.0));
        assert_eq!(single[0].color, Hsla::from(rgba(0x07080d66)));

        let multi =
            parse_css_box_shadows("0px 1px 2px 0px #07080d80, 0px 6px 16px -2px #07080d73");
        assert_eq!(multi.len(), 2);
        assert_eq!(multi[1].offset, Point::new(px(0.0), px(6.0)));
        assert_eq!(multi[1].blur_radius, px(16.0));
        assert_eq!(multi[1].spread_radius, px(-2.0));
        assert_eq!(multi[1].color, Hsla::from(rgba(0x07080d73)));

        assert!(parse_css_box_shadows("not-a-shadow").is_empty());
    }

    #[test]
    fn apply_moon_color_defaults_derives_from_theme_and_status_colors() {
        let base = zed_default_dark();
        let mut refinement = MoonColorsRefinement::default();
        apply_moon_color_defaults(
            base.colors(),
            base.status(),
            base.appearance(),
            &mut refinement,
        );

        let mut moon = MoonColors::dark();
        moon.refine(&refinement);

        assert_eq!(moon.accent_human, base.colors().text_accent);
        assert_eq!(moon.accent_agent, base.status().warning);
        assert_eq!(moon.surface_sunken, base.colors().editor_background);
        assert_eq!(moon.border_control, base.colors().border);
    }
}
