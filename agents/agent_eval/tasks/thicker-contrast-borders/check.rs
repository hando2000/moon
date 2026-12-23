
#[cfg(test)]
mod eval_check {
    use super::*;

    #[test]
    fn contrast_makes_borders_thicker() {
        let family = refine_theme_family(
            serde_json::from_slice(include_bytes!("../../../assets/themes/moon/moon.json")).unwrap(),
        );
        for theme in family.themes {
            for width in [1.0, 1.5, 3.0] {
                let mut theme = theme.clone();
                theme.styles.moon_tokens.border_width = gpui::px(width);
                theme.styles.moon_tokens.focus_glow_blur = gpui::px(8.0);
                let theme = Arc::new(theme);
                let enabled = apply_increase_contrast(theme.clone(), true);
                assert_eq!(enabled.moon_tokens().border_width, gpui::px(f32::max(width, 1.5)));
                assert_eq!(enabled.moon_tokens().focus_glow_blur, gpui::px(0.0));
                let disabled = apply_increase_contrast(theme, false);
                assert_eq!(disabled.moon_tokens().border_width, gpui::px(width));
                assert_eq!(disabled.moon_tokens().focus_glow_blur, gpui::px(8.0));
            }
        }
    }
}
