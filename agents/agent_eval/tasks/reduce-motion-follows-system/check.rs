
#[cfg(test)]
mod eval_check {
    use super::ReduceMotionMode;

    #[test]
    fn the_system_decides_by_default() {
        assert_eq!(ReduceMotionMode::default(), ReduceMotionMode::System);
        for (text, mode, with, without) in [
            ("\"system\"", ReduceMotionMode::System, true, false),
            ("\"on\"", ReduceMotionMode::On, true, true),
            ("\"off\"", ReduceMotionMode::Off, false, false),
        ] {
            assert_eq!(serde_json::from_str::<ReduceMotionMode>(text).unwrap(), mode);
            assert_eq!(serde_json::to_string(&mode).unwrap(), text);
            assert_eq!((mode.enabled(true), mode.enabled(false)), (with, without));
        }
    }
}
