
#[cfg(test)]
mod eval_check {
    use super::*;
    use gpui::AppContext as _;

    #[gpui::test]
    fn a_reminder_fires_once_unless_resolved(cx: &mut gpui::TestAppContext) {
        let fired = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let reminders = cx.update(|cx| cx.new(|_| ApprovalReminders::default()));
        let request = |key: &str, name: &'static str, seconds, cx: &mut gpui::TestAppContext| {
            let fired = fired.clone();
            reminders.update(cx, |reminders, cx| {
                reminders.requested(key.into(), Duration::from_secs(seconds), cx, move |_| {
                    fired.borrow_mut().push(name)
                });
            });
        };
        request("pending", "pending", 600, cx);
        request("resolved", "resolved", 600, cx);
        request("again", "old", 600, cx);
        request("again", "new", 900, cx);
        reminders.update(cx, |reminders, _| reminders.resolved("resolved"));
        let wait = |seconds, cx: &mut gpui::TestAppContext| {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_secs(seconds));
            cx.run_until_parked();
        };
        wait(599, cx);
        assert!(fired.borrow().is_empty());
        wait(1, cx);
        assert_eq!(*fired.borrow(), ["pending"]);
        wait(300, cx);
        assert_eq!(*fired.borrow(), ["pending", "new"]);
        wait(3600, cx);
        assert_eq!(fired.borrow().len(), 2);
    }
}
