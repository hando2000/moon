
#[cfg(test)]
mod eval_check {
    use super::*;

    use gpui::Rgba;

    #[test]
    fn colors_change_with_the_easing() {
        assert_eq!(hover_press_duration(false), MoonDuration::QUICK);
        assert_eq!(hover_press_duration(true), MoonDuration::REDUCED_CROSSFADE);
        let milliseconds = Duration::from_millis;
        assert_eq!(moon_ease_progress(Duration::ZERO, milliseconds(90)), 0.0);
        assert_eq!(moon_ease_progress(milliseconds(500), milliseconds(90)), 1.0);
        assert_eq!(moon_ease_progress(Duration::ZERO, Duration::ZERO), 1.0);
        assert!((moon_ease_progress(milliseconds(45), milliseconds(90)) - 0.9614).abs() < 0.002);

        let color = |r, g, b, a| gpui::Hsla::from(Rgba { r, g, b, a });
        let (red, green) = (color(1.0, 0.0, 0.0, 1.0), color(0.0, 1.0, 0.0, 0.5));
        for (t, expected) in [
            (0.5, [0.5, 0.5, 0.0, 0.75]),
            (-1.0, [1.0, 0.0, 0.0, 1.0]),
            (2.0, [0.0, 1.0, 0.0, 0.5]),
        ] {
            let mixed = Rgba::from(lerp_hsla(red, green, t));
            for (actual, expected) in [mixed.r, mixed.g, mixed.b, mixed.a].into_iter().zip(expected) {
                assert!((actual - expected).abs() < 0.01, "{t}: {mixed:?}");
            }
        }
    }
}
