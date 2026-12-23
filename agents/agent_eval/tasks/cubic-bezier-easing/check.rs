
#[cfg(test)]
mod eval_check {
    use super::*;

    #[test]
    fn the_curve_is_evaluated_at_x() {
        let ease_out = cubic_bezier(0.22, 1.0, 0.36, 1.0);
        assert_eq!((ease_out(0.0), ease_out(1.0)), (0.0, 1.0));
        assert_eq!((ease_out(-1.0), ease_out(2.0)), (0.0, 1.0));
        assert!((ease_out(0.5) - 0.96138).abs() < 0.002);
        let ease = cubic_bezier(0.25, 0.1, 0.25, 1.0);
        assert!((ease(0.5) - 0.8024).abs() < 0.002);
        let linear = cubic_bezier(0.0, 0.0, 1.0, 1.0);
        assert!((linear(0.25) - 0.25).abs() < 0.001);
    }
}
