
#[cfg(test)]
mod eval_check {
    use super::*;

    #[gpui::test]
    fn reduced_motion_replaces_every_duration(cx: &mut gpui::TestAppContext) {
        assert_eq!(MoonDuration::MOONRISE, Duration::from_millis(480));
        assert_eq!(MoonDuration::REDUCED, Duration::from_millis(120));
        cx.update(|cx| {
            for reduce in [true, false] {
                cx.set_reduce_motion_override(Some(reduce));
                assert_eq!(reduced(cx), reduce);
                for duration in [MoonDuration::QUICK, MoonDuration::MOONRISE] {
                    let expected = if reduce { MoonDuration::REDUCED } else { duration };
                    assert_eq!(motion_duration(duration, cx), expected);
                }
            }
        });
    }
}
