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

/// Review G02-1, item 1: a line the person typed that repeats the agent's text is still theirs.
#[test]
fn human_line_equal_to_agent_text_survives_reject() {
    let mut review = FileReview::new("base\n");
    review.agent_write("agent\n");
    review.human_edit("agent\nagent\n");
    review.agent_write("agent\nagent\n");
    assert_eq!(review.hunks()[0].status, HunkStatus::Conflicted);
    assert!(review.reject(0).is_err());
    assert_eq!(review.current(), "agent\nagent\n");
}

#[test]
fn blank_lines_the_person_typed_count_too() {
    let mut review = FileReview::new("a\nb\n");
    review.agent_write("a\nB\nb\n");
    review.human_edit("a\nB\n\n   \nb\n");
    review.agent_write("a\nB\n\n   \nb\nc\n");
    let hunks = review.hunks();
    assert_eq!(hunks[0].status, HunkStatus::Conflicted);
    assert!(review.reject(0).is_err());
}

#[test]
fn many_agent_writes_never_turn_a_person_line_into_the_agent_s() {
    let mut review = FileReview::new("one\ntwo\n");
    review.agent_write("one\nTWO\n");
    review.human_edit("one\nTWO\nmine\n");
    for round in 0..5 {
        review.agent_write(format!("one\nTWO {round}\nmine\n"));
    }
    while let Some(index) = review
        .hunks()
        .iter()
        .position(|hunk| hunk.status == HunkStatus::Pending)
    {
        review.reject(index).expect("pending hunk rejects");
    }
    assert!(review.current().contains("mine\n"));
}

/// Review G02-2, item 1: the agent edits part of a line the person typed.
#[test]
fn agent_editing_part_of_a_person_line_does_not_take_it_over() {
    let mut review = FileReview::new("base\n");
    review.agent_write("agent\n");
    review.human_edit("agent HUMAN\n");
    review.agent_write("agent HUMAN!\n");
    assert_eq!(review.hunks()[0].status, HunkStatus::Conflicted);
    assert!(review.reject(0).is_err());
    assert!(review.current().contains("HUMAN"));
}
