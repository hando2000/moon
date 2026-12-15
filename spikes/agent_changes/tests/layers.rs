//! Two sessions on one file (02a §1.5, UC-06 A2).

use agent_changes_spike::layers::FileLayers;
use agent_changes_spike::model::HunkStatus;

const START: &str = "a\nb\nc\nd\ne\n";

#[test]
fn separate_regions_stay_with_their_own_session() {
    let mut file = FileLayers::new(START);
    file.agent_write("claude", "a\nB\nc\nd\ne\n");
    file.agent_write("codex", "a\nB\nc\nD\ne\n");

    assert_eq!(file.statuses("claude"), [HunkStatus::Pending]);
    assert_eq!(file.statuses("codex"), [HunkStatus::Pending]);
    // Codex's B already holds Claude's pending change.
    assert_eq!(file.review("codex").map(|review| review.baseline()), Some("a\nB\nc\nd\ne\n"));
    // Codex's line must not show up as Claude's.
    assert_eq!(file.review("claude").map(|review| review.baseline()), Some("a\nb\nc\nD\ne\n"));
}

#[test]
fn overwriting_another_session_marks_its_hunk_conflicted() {
    let mut file = FileLayers::new(START);
    file.agent_write("claude", "a\nB\nc\nd\ne\n");
    file.agent_write("codex", "a\nB2\nc\nd\ne\n");

    assert_eq!(file.statuses("claude"), [HunkStatus::Conflicted]);
    assert_eq!(file.statuses("codex"), [HunkStatus::Pending]);
    assert!(file.reject("claude", 0).is_err());
}

#[test]
fn rejecting_the_later_session_brings_the_earlier_one_back() {
    let mut file = FileLayers::new(START);
    file.agent_write("claude", "a\nB\nc\nd\ne\n");
    file.agent_write("codex", "a\nB2\nc\nd\ne\n");
    file.reject("codex", 0).expect("codex hunk is pending");

    assert_eq!(file.current(), "a\nB\nc\nd\ne\n");
    assert_eq!(file.statuses("claude"), [HunkStatus::Pending]);
    file.reject("claude", 0).expect("claude hunk is pending again");
    assert_eq!(file.current(), START);
}

#[test]
fn accepting_the_later_session_leaves_the_earlier_one_alone() {
    let mut file = FileLayers::new(START);
    file.agent_write("claude", "a\nB\nc\nd\ne\n");
    file.agent_write("codex", "a\nB\nc\nD\ne\n");
    file.accept("codex", 0).expect("pending");

    assert_eq!(file.statuses("claude"), [HunkStatus::Pending]);
    assert!(file.statuses("codex").is_empty());
}

#[test]
fn reviewed_bottom_layers_collapse() {
    let mut file = FileLayers::new(START);
    file.agent_write("claude", "a\nB\nc\nd\ne\n");
    file.agent_write("codex", "a\nB\nc\nD\ne\n");
    file.accept("claude", 0).expect("pending");
    file.collapse_reviewed();

    assert_eq!(file.sessions(), ["codex"]);
    file.reject("codex", 0).expect("pending");
    assert_eq!(file.current(), "a\nB\nc\nd\ne\n");
}
