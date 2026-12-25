use crate::contract_tests::{self, TrackerContract};
use crate::in_memory::MemoryTracker;

#[test]
fn review_invariants() {
    contract_tests::contract(MemoryTracker::default);
}

#[test]
fn epochs_are_independent_and_accept_all_undo_restores_hunks() {
    let mut tracker = MemoryTracker::default();
    tracker.initialize("original\n");
    tracker.agent_write("agent\n");
    let first = tracker.open_epoch();
    let second = tracker.open_epoch();
    let before = tracker.hunks();
    let decision = tracker.accept_all(first).expect("accept first");
    assert_eq!(tracker.undo_last(second).expect("other epoch"), None);
    assert_eq!(
        tracker.undo_last(first).expect("first epoch"),
        Some(decision)
    );
    assert_eq!(tracker.hunks(), before);
    assert_eq!(tracker.undo_last(first).expect("empty epoch"), None);
}

#[test]
fn conflicting_undo_does_not_change_state() {
    let mut tracker = MemoryTracker::default();
    tracker.initialize("original\n");
    tracker.agent_write("agent\n");
    let first = tracker.open_epoch();
    let second = tracker.open_epoch();
    let earlier = tracker.accept_all(first).expect("accept first");
    tracker.agent_write("later\n");
    tracker.accept_all(second).expect("accept second");
    let before = (
        tracker.baseline().to_owned(),
        tracker.current().to_owned(),
        tracker.hunks(),
    );
    assert!(tracker.undo(earlier).is_err());
    assert_eq!(
        (
            tracker.baseline().to_owned(),
            tracker.current().to_owned(),
            tracker.hunks()
        ),
        before
    );
}

#[gpui::test]
async fn service_decisions_are_atomic_and_scoped_to_epochs(cx: &mut gpui::TestAppContext) {
    use crate::in_memory::InMemoryBackend;
    use crate::{
        AgentChangeTracker, AgentHunk, BaselineSource, HunkFilter, HunkId, HunkStatus, HunkText,
        SessionKey,
    };
    use gpui::AppContext;
    use std::{path::PathBuf, rc::Rc};
    let session = SessionKey {
        session_id: "one".into(),
        provider: "test".into(),
        label: "One".into(),
    };
    let other = SessionKey {
        session_id: "two".into(),
        provider: "test".into(),
        label: "Two".into(),
    };
    let backend = Rc::new(InMemoryBackend::default());
    for index in 0..2 {
        backend
            .insert_hunk(
                PathBuf::from(format!("/file{index}")),
                AgentHunk {
                    id: HunkId(index),
                    session: session.clone(),
                    path: project::ProjectPath::root_path(project::WorktreeId::from_usize(
                        index as usize,
                    )),
                    status: HunkStatus::Pending,
                    baseline_range: text::Point::zero()..text::Point::zero(),
                    current_range: text::Anchor::min_max_range_for_buffer(
                        text::BufferId::new(index + 1).expect("buffer id"),
                    ),
                    additions: 1,
                    deletions: 1,
                    baseline_source: BaselineSource::PreWrite,
                    partial: false,
                },
                "original\n".into(),
                "agent\n".into(),
                "agent\nhuman\n".into(),
            )
            .expect("insert hunk");
    }
    let tracker = cx.update(|cx| cx.new(|_| AgentChangeTracker::new(backend.clone())));
    assert_eq!(
        tracker.read_with(cx, |tracker, cx| tracker.hunk_text(HunkId(0), cx)),
        Some(HunkText {
            before: "original\n".into(),
            after: "agent\nhuman\n".into(),
        })
    );
    assert_eq!(
        tracker.read_with(cx, |tracker, cx| tracker.hunk_text(HunkId(9), cx)),
        None
    );
    let first = tracker.update(cx, |tracker, cx| {
        tracker.open_review_epoch(session.clone(), cx)
    });
    let second = tracker.update(cx, |tracker, cx| {
        tracker.open_review_epoch(session.clone(), cx)
    });
    let inline = tracker.update(cx, |tracker, cx| tracker.inline_epoch(&session, cx));
    assert_eq!(
        inline,
        tracker.update(cx, |tracker, cx| tracker.inline_epoch(&session, cx))
    );
    assert_ne!(inline, first);
    let foreign = tracker.update(cx, |tracker, cx| tracker.open_review_epoch(other, cx));
    assert!(
        tracker
            .update(cx, |tracker, cx| tracker.accept(foreign, &[HunkId(0)], cx))
            .is_err()
    );
    let decision = tracker
        .update(cx, |tracker, cx| {
            tracker.accept(first, &[HunkId(0), HunkId(1)], cx)
        })
        .expect("accept all");
    assert_eq!(
        tracker
            .update(cx, |tracker, cx| tracker.undo_last(second, cx))
            .await
            .expect("empty epoch"),
        None
    );
    assert_eq!(
        tracker
            .update(cx, |tracker, cx| tracker.undo_last(first, cx))
            .await
            .expect("undo all"),
        Some(decision)
    );
    assert_eq!(
        tracker.read_with(cx, |tracker, cx| tracker
            .pending_count(HunkFilter::Project, cx)),
        2
    );
    let decision = tracker
        .update(cx, |tracker, cx| {
            tracker.reject(second, &[HunkId(0), HunkId(1)], cx)
        })
        .await
        .expect("reject all");
    assert_eq!(
        backend.current(HunkId(0)).as_deref(),
        Some("original\nhuman\n")
    );
    backend
        .set_current(HunkId(1), "human changed later".into())
        .expect("edit");
    assert!(
        tracker
            .update(cx, |tracker, cx| tracker.undo(decision, cx))
            .await
            .is_err()
    );
    assert_eq!(
        backend.current(HunkId(0)).as_deref(),
        Some("original\nhuman\n")
    );
}
