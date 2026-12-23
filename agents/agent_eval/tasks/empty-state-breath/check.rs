
#[cfg(test)]
mod eval_check {
    use super::*;

    #[test]
    fn the_picture_breathes() {
        let opacity = |milliseconds| {
            empty_state_breath_opacity(std::time::Duration::from_millis(milliseconds))
        };
        for (milliseconds, expected) in [
            (0, 1.0),
            (1000, 0.85),
            (2000, 0.7),
            (3000, 0.85),
            (4000, 1.0),
            (6000, 0.7),
        ] {
            let actual = opacity(milliseconds);
            assert!((actual - expected).abs() < 0.01, "{milliseconds} ms: {actual}");
        }
        assert!(opacity(400) > 0.98, "the easing starts slowly");
    }
}
