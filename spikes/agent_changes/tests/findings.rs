//! Cases found while writing the spike (DESIGN.md, "Phát hiện").

use agent_changes_spike::model::{FileReview, HunkStatus, Resolution};

/// Finding 2: a person's edit inside an agent hunk must stay `Conflicted` after the agent writes
/// the file again, otherwise Reject silently deletes what the person typed.
#[test]
fn second_agent_write_does_not_launder_a_human_edit() {
    let mut review = FileReview::new("a\nb\nc\n");
    review.agent_write("a\nB\nc\n");
    review.human_edit("a\nB typed by a person\nc\n");
    assert_eq!(review.hunks()[0].status, HunkStatus::Conflicted);

    review.agent_write("a\nB typed by a person\nc\nd\n");
    let hunks = review.hunks();
    assert_eq!(hunks.len(), 2);
    assert_eq!(hunks[0].current_lines, 1..2);
    assert_eq!(hunks[0].status, HunkStatus::Conflicted);
    assert!(review.reject(0).is_err());
    // The agent's own new line is still an ordinary pending hunk.
    assert_eq!(hunks[1].status, HunkStatus::Pending);
}

#[test]
fn take_agent_puts_back_what_the_agent_wrote() {
    let mut review = FileReview::new("a\nb\nc\n");
    review.agent_write("a\nB\nc\n");
    review.human_edit("a\nB!\nc\n");
    review.resolve(0, Resolution::TakeAgent).expect("conflicted hunk resolves");
    assert_eq!(review.current(), "a\nB\nc\n");
    assert_eq!(review.hunks()[0].status, HunkStatus::Pending);
}

#[test]
fn keep_mine_accepts_the_person_version() {
    let mut review = FileReview::new("a\nb\nc\n");
    review.agent_write("a\nB\nc\n");
    review.human_edit("a\nB!\nc\n");
    review.resolve(0, Resolution::KeepMine).expect("conflicted hunk resolves");
    assert!(review.hunks().is_empty());
    assert_eq!(review.baseline(), "a\nB!\nc\n");
}
