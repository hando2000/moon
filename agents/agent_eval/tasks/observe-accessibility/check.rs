
#[cfg(test)]
mod eval_check {
    use std::{cell::RefCell, rc::Rc};

    #[gpui::test]
    fn observers_see_each_change_once(cx: &mut crate::TestAppContext) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let subscription = cx.update(|cx| {
            assert_eq!(cx.accessibility_options(), crate::AccessibilityOptions::default());
            let seen = seen.clone();
            cx.observe_accessibility(move |cx| seen.borrow_mut().push(cx.reduce_motion()))
        });
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            cx.set_reduce_motion(true);
            cx.set_reduce_motion(false);
        });
        assert_eq!(*seen.borrow(), [true, false]);
        drop(subscription);
        cx.update(|cx| cx.set_reduce_motion(true));
        assert_eq!(seen.borrow().len(), 2);
    }
}
