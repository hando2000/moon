use gpui::{App, BoxShadow, point, px};
use theme::ActiveTheme;

/// Moon elevation index for elevated surfaces (`e0`..=`e5`).
///
/// Matches `theme::MoonTokens::elevation` slots and design-token `elevation-N`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoonElevationLevel {
    /// e0 — flush with the surface (no rim).
    E0 = 0,
    /// e1 — raised cards / active tabs.
    E1 = 1,
    /// e2 — float: popover, dropdown, tooltip.
    E2 = 2,
    /// e3 — overlay: command palette / Moon Bar, toast.
    E3 = 3,
    /// e4 — modal: dialogs and confirms.
    E4 = 4,
    /// e5 — moonrise: splash / onboarding cards.
    E5 = 5,
}

impl MoonElevationLevel {
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Box shadows for a Moon elevated surface: theme elevation shadows plus a
/// directional 1px top-left rim approximating HTML `.m-rim`
/// (`rim-light-start` → `rim-light-end` at ~45%).
///
/// Eclipse / high-contrast themes skip the rim (seam borders replace it) and
/// may also omit elevation shadows.
pub fn moon_elevated_shadows(level: MoonElevationLevel, cx: &App) -> Vec<BoxShadow> {
    let theme = cx.theme();
    let moon = theme.moon();
    let tokens = theme.moon_tokens();
    let elevation = &tokens.elevation[level.index()];
    let mut shadows: Vec<BoxShadow> = elevation.shadows.iter().cloned().collect();

    if tokens.high_contrast || elevation.rim_alpha <= 0.0 {
        return shadows;
    }

    // `rim_light_start` already encodes stop alpha; do not multiply by rim_alpha again.
    // Primary top edge (strongest stop of the 135° gradient).
    shadows.push(BoxShadow {
        color: moon.rim_light_start,
        offset: point(px(0.), px(1.)),
        blur_radius: px(0.),
        spread_radius: px(0.),
        inset: true,
    });
    // Softer left edge so the rim reads directional rather than a flat top highlight.
    shadows.push(BoxShadow {
        color: moon.rim_light_start.opacity(0.45),
        offset: point(px(1.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(0.),
        inset: true,
    });

    shadows
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn elevated_shadows_include_directional_rim_outside_eclipse(cx: &mut TestAppContext) {
        cx.update(|cx| {
            theme::init(theme::LoadThemes::JustBase, cx);
        });
        cx.update(|cx| {
            let shadows = moon_elevated_shadows(MoonElevationLevel::E3, cx);
            assert!(
                shadows.iter().any(|shadow| shadow.inset),
                "expected inset rim shadow(s) for elev-3"
            );
            assert!(
                shadows
                    .iter()
                    .any(|shadow| shadow.inset && shadow.offset.y > px(0.)),
                "expected top-edge rim"
            );
            assert!(
                shadows
                    .iter()
                    .any(|shadow| shadow.inset && shadow.offset.x > px(0.)),
                "expected left-edge rim"
            );
        });
    }
}
