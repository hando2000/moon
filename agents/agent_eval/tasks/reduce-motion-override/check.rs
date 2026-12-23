
#[cfg(test)]
mod eval_check {
    #[gpui::test]
    fn the_override_wins_and_can_be_removed(cx: &mut crate::TestAppContext) {
        let system = |reduce_motion| crate::AccessibilityOptions {
            reduce_motion,
            ..Default::default()
        };
        for (system_reduces, value, expected) in [
            (true, None, true),
            (false, None, false),
            (true, Some(false), false),
            (false, Some(true), true),
            (true, None, true),
        ] {
            cx.set_accessibility_options(system(system_reduces));
            cx.update(|cx| {
                cx.set_reduce_motion_override(value);
                assert_eq!(cx.reduce_motion(), expected);
            });
        }
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            assert!(!cx.reduce_motion());
        });
    }

    #[gpui::test]
    fn a_system_change_reaches_the_observers(cx: &mut crate::TestAppContext) {
        let seen = std::rc::Rc::new(std::cell::Cell::new(0));
        cx.update(|cx| {
            let seen = seen.clone();
            cx.observe_accessibility(move |_| seen.set(seen.get() + 1)).detach();
        });
        cx.set_accessibility_options(crate::AccessibilityOptions {
            reduce_motion: true,
            ..Default::default()
        });
        assert_eq!(seen.get(), 1);
        cx.read(|cx| assert!(cx.reduce_motion()));
    }
}
