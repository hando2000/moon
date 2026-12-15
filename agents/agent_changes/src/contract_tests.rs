use std::fmt::Debug;

/// A fixture adapter for implementations of the review contract.
pub trait TrackerContract {
    type Epoch: Copy;
    type Decision: Copy;
    type Hunks: Clone + Debug + PartialEq;

    fn initialize(&mut self, baseline: &str);
    fn agent_write(&mut self, text: &str);
    fn human_append(&mut self, text: &str);
    fn open_epoch(&mut self) -> Self::Epoch;
    fn accept_all(&mut self, epoch: Self::Epoch) -> Self::Decision;
    fn reject_all(&mut self, epoch: Self::Epoch) -> Self::Decision;
    fn undo(&mut self, decision: Self::Decision) -> anyhow::Result<()>;
    fn undo_last(&mut self, epoch: Self::Epoch) -> anyhow::Result<Option<Self::Decision>>;
    fn restart(&mut self);
    fn baseline(&self) -> String;
    fn current(&self) -> String;
    fn hunks(&self) -> Self::Hunks;
}

pub fn contract<F: TrackerContract>(mut new: impl FnMut() -> F) {
    let mut tracker = new();
    tracker.initialize("original\n");
    tracker.agent_write("agent\n");
    tracker.human_append("human\n");
    let epoch = tracker.open_epoch();
    let decision = tracker.reject_all(epoch);
    assert!(tracker.current().contains("human\n"));
    tracker.undo(decision).expect("undo reject");
    assert!(tracker.current().contains("human\n"));

    let mut tracker = new();
    tracker.initialize("original\n");
    tracker.agent_write("agent\n");
    let epoch = tracker.open_epoch();
    tracker.reject_all(epoch);
    assert_eq!(tracker.current(), "original\n");

    let mut tracker = new();
    tracker.initialize("original\n");
    tracker.agent_write("agent\n");
    let epoch = tracker.open_epoch();
    tracker.accept_all(epoch);
    assert_eq!(tracker.baseline(), tracker.current());

    for accept in [false, true] {
        let mut tracker = new();
        tracker.initialize("original\n");
        tracker.agent_write("agent\n");
        tracker.human_append("human\n");
        let before = (tracker.baseline(), tracker.current(), tracker.hunks());
        let epoch = tracker.open_epoch();
        let decision = if accept {
            tracker.accept_all(epoch)
        } else {
            tracker.reject_all(epoch)
        };
        tracker.undo(decision).expect("undo decision");
        assert_eq!(
            (tracker.baseline(), tracker.current(), tracker.hunks()),
            before
        );
    }

    let mut tracker = new();
    tracker.initialize("original\n");
    tracker.agent_write("agent\n");
    let before = tracker.hunks();
    tracker.restart();
    assert_eq!(tracker.hunks(), before);
}
