
#[cfg(test)]
mod eval_check {
    use super::*;

    #[gpui::test]
    fn only_working_sessions_are_counted(cx: &mut gpui::TestAppContext) {
        let directory = FakeSessionDirectory::with_working_sessions(3);
        cx.update(|cx| {
            assert_eq!(directory.sessions(cx).len(), 3);
            assert_eq!(directory.working_session_count(cx), 3);
            for (phase, count) in [
                (SessionPhase::WarmingUp, 3),
                (SessionPhase::Ready, 2),
                (SessionPhase::WaitingInput, 2),
                (SessionPhase::RateLimited { until: None }, 2),
            ] {
                directory.sessions.borrow_mut()[0].phase = phase;
                assert_eq!(directory.working_session_count(cx), count);
            }
            assert_eq!(FakeSessionDirectory::new().working_session_count(cx), 0);
        });
    }
}
