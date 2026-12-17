use proptest::prelude::*;

use crate::Resolution;
use crate::layers::{FileDecision, FileLayers};
use crate::review::{FileReview, LayerId, Origin, ReviewStatus};

const CLAUDE: LayerId = LayerId(1);
const CODEX: LayerId = LayerId(2);

fn statuses(file: &FileLayers, layer: LayerId) -> Vec<ReviewStatus> {
    file.hunks(layer).iter().map(|hunk| hunk.status).collect()
}

fn human(review: &mut FileReview, content: &str) {
    review.outside_edit(content, Origin::Human);
}

#[test]
fn second_agent_write_does_not_launder_a_human_edit() {
    let mut review = FileReview::new("a\nb\nc\n");
    review.agent_write("a\nB\nc\n");
    human(&mut review, "a\nB typed by a person\nc\n");
    assert_eq!(
        review.hunks()[0].status,
        ReviewStatus::Conflicted(Origin::Human)
    );

    review.agent_write("a\nB typed by a person\nc\nd\n");
    let hunks = review.hunks();
    assert_eq!(hunks.len(), 2);
    assert_eq!(hunks[0].current_lines, 1..2);
    assert_eq!(hunks[0].status, ReviewStatus::Conflicted(Origin::Human));
    assert!(review.reject(&[0]).is_err());
    assert_eq!(hunks[1].status, ReviewStatus::Pending);
}

#[test]
fn take_agent_puts_back_what_the_agent_wrote() {
    let mut review = FileReview::new("a\nb\nc\n");
    review.agent_write("a\nB\nc\n");
    human(&mut review, "a\nB!\nc\n");
    review
        .resolve(0, Resolution::TakeAgent)
        .expect("conflicted hunk resolves");
    assert_eq!(review.current(), "a\nB\nc\n");
    assert_eq!(review.hunks()[0].status, ReviewStatus::Pending);
}

#[test]
fn hunk_text_returns_the_tracked_before_and_after_content() {
    let mut review = FileReview::new("keep\nbefore\nend\n");
    review.agent_write("keep\nafter\nend\n");

    assert_eq!(
        review.hunk_text(0),
        Some(("before\n".to_owned(), "after\n".to_owned()))
    );
    assert_eq!(review.hunk_text(1), None);
}

#[test]
fn keep_mine_accepts_the_person_version() {
    let mut review = FileReview::new("a\nb\nc\n");
    review.agent_write("a\nB\nc\n");
    human(&mut review, "a\nB!\nc\n");
    review
        .resolve(0, Resolution::KeepMine)
        .expect("conflicted hunk resolves");
    assert!(review.hunks().is_empty());
    assert_eq!(review.baseline(), "a\nB!\nc\n");
}

#[test]
fn restore_baseline_resolves_to_the_original_text() {
    let mut review = FileReview::new("a\nb\nc\n");
    review.agent_write("a\nB\nc\n");
    human(&mut review, "a\nB!\nc\n");
    review
        .resolve(0, Resolution::RestoreBaseline)
        .expect("conflicted hunk resolves");
    assert_eq!(review.current(), "a\nb\nc\n");
    assert!(review.hunks().is_empty());
}

#[test]
fn resolve_refuses_a_pending_hunk() {
    let mut review = FileReview::new("a\n");
    review.agent_write("b\n");
    assert!(review.resolve(0, Resolution::KeepMine).is_err());
}

#[test]
fn human_line_equal_to_agent_text_survives_reject() {
    let mut review = FileReview::new("base\n");
    review.agent_write("agent\n");
    human(&mut review, "agent\nagent\n");
    review.agent_write("agent\nagent\n");
    assert!(matches!(
        review.hunks()[0].status,
        ReviewStatus::Conflicted(Origin::Human)
    ));
    assert!(review.reject(&[0]).is_err());
    assert_eq!(review.current(), "agent\nagent\n");
}

#[test]
fn blank_lines_the_person_typed_count_too() {
    let mut review = FileReview::new("a\nb\n");
    review.agent_write("a\nB\nb\n");
    human(&mut review, "a\nB\n\n   \nb\n");
    review.agent_write("a\nB\n\n   \nb\nc\n");
    assert!(matches!(
        review.hunks()[0].status,
        ReviewStatus::Conflicted(Origin::Human)
    ));
    assert!(review.reject(&[0]).is_err());
}

#[test]
fn many_agent_writes_never_turn_a_person_line_into_the_agent_s() {
    let mut review = FileReview::new("one\ntwo\n");
    review.agent_write("one\nTWO\n");
    human(&mut review, "one\nTWO\nmine\n");
    for round in 0..5 {
        review.agent_write(format!("one\nTWO {round}\nmine\n"));
    }
    while let Some(index) = review
        .hunks()
        .iter()
        .position(|hunk| hunk.status == ReviewStatus::Pending)
    {
        review.reject(&[index]).expect("pending hunk rejects");
    }
    assert!(review.current().contains("mine\n"));
}

#[test]
fn agent_editing_part_of_a_person_line_does_not_take_it_over() {
    let mut review = FileReview::new("base\n");
    review.agent_write("agent\n");
    human(&mut review, "agent HUMAN\n");
    review.agent_write("agent HUMAN!\n");
    assert!(matches!(
        review.hunks()[0].status,
        ReviewStatus::Conflicted(Origin::Human)
    ));
    assert!(review.reject(&[0]).is_err());
    assert!(review.current().contains("HUMAN"));
}

#[test]
fn a_person_deleting_inside_an_agent_hunk_is_named_as_the_author() {
    let mut review = FileReview::new("a\nb\nc\nd\n");
    review.agent_write("a\nB\nC\nd\n");
    human(&mut review, "a\nB\nd\n");
    assert_eq!(
        review.hunks()[0].status,
        ReviewStatus::Conflicted(Origin::Human)
    );
}

#[test]
fn a_write_outside_moon_inside_an_agent_hunk_is_external() {
    let mut review = FileReview::new("a\nb\nc\n");
    review.agent_write("a\nB\nc\n");
    review.outside_edit("a\nB from disk\nc\n", Origin::External);
    assert_eq!(
        review.hunks()[0].status,
        ReviewStatus::Conflicted(Origin::External)
    );
}

#[test]
fn edits_away_from_agent_hunks_join_the_baseline() {
    let mut review = FileReview::new("a\nb\nc\nd\ne\n");
    review.agent_write("a\nB\nc\nd\ne\n");
    human(&mut review, "a\nB\nc\nd\nE\n");
    assert_eq!(review.baseline(), "a\nb\nc\nd\nE\n");
    assert_eq!(review.hunks().len(), 1);
    review.reject(&[0]).expect("pending");
    assert_eq!(review.current(), "a\nb\nc\nd\nE\n");
}

#[test]
fn several_hunks_decide_together() {
    let mut review = FileReview::new("a\nb\nc\nd\ne\n");
    review.agent_write("A\nb\nC\nd\nE\n");
    assert_eq!(review.hunks().len(), 3);
    review.reject(&[0, 2]).expect("pending");
    assert_eq!(review.current(), "a\nb\nC\nd\ne\n");
    review.accept(&[0]).expect("pending");
    assert_eq!(review.baseline(), review.current());
    assert!(review.reject(&[0, 0]).is_err());
}

#[test]
fn saved_parts_restore_the_same_review() {
    let mut review = FileReview::new("a\nb\nc\nd\n");
    review.agent_write("a\nB\nC\nd\n");
    human(&mut review, "a\nB\nd\nmine\n");
    let restored = FileReview::restore(
        review.baseline().into(),
        review.agent().into(),
        review.current().into(),
        review.origins().to_vec(),
        review.removals().to_vec(),
    )
    .expect("parts are consistent");
    assert_eq!(restored, review);
    assert!(
        FileReview::restore(
            "a\n".into(),
            "a\n".into(),
            "a\nb\n".into(),
            vec![Origin::Baseline],
            vec![None; 3],
        )
        .is_err()
    );
}

const START: &str = "a\nb\nc\nd\ne\n";

#[test]
fn separate_regions_stay_with_their_own_session() {
    let mut file = FileLayers::new(START);
    file.agent_write(CLAUDE, "a\nB\nc\nd\ne\n");
    file.agent_write(CODEX, "a\nB\nc\nD\ne\n");

    assert_eq!(statuses(&file, CLAUDE), [ReviewStatus::Pending]);
    assert_eq!(statuses(&file, CODEX), [ReviewStatus::Pending]);
    assert_eq!(
        file.review(CODEX).map(FileReview::baseline),
        Some("a\nB\nc\nd\ne\n")
    );
    assert_eq!(
        file.review(CLAUDE).map(FileReview::baseline),
        Some("a\nb\nc\nD\ne\n")
    );
}

#[test]
fn overwriting_another_session_marks_its_hunk_edited_by_that_session() {
    let mut file = FileLayers::new(START);
    file.agent_write(CLAUDE, "a\nB\nc\nd\ne\n");
    file.agent_write(CODEX, "a\nB2\nc\nd\ne\n");

    assert_eq!(
        statuses(&file, CLAUDE),
        [ReviewStatus::Conflicted(Origin::OtherSession(CODEX))]
    );
    assert_eq!(statuses(&file, CODEX), [ReviewStatus::Pending]);
    assert!(file.reject(CLAUDE, &[0]).is_err());
}

#[test]
fn rejecting_the_later_session_brings_the_earlier_one_back() {
    let mut file = FileLayers::new(START);
    file.agent_write(CLAUDE, "a\nB\nc\nd\ne\n");
    file.agent_write(CODEX, "a\nB2\nc\nd\ne\n");
    file.reject(CODEX, &[0]).expect("codex hunk is pending");

    assert_eq!(file.current(), "a\nB\nc\nd\ne\n");
    assert_eq!(statuses(&file, CLAUDE), [ReviewStatus::Pending]);
    file.reject(CLAUDE, &[0])
        .expect("claude hunk is pending again");
    assert_eq!(file.current(), START);
}

#[test]
fn accepting_the_later_session_leaves_the_earlier_one_alone() {
    let mut file = FileLayers::new(START);
    file.agent_write(CLAUDE, "a\nB\nc\nd\ne\n");
    file.agent_write(CODEX, "a\nB\nc\nD\ne\n");
    file.accept(CODEX, &[0]).expect("pending");

    assert_eq!(statuses(&file, CLAUDE), [ReviewStatus::Pending]);
    assert!(statuses(&file, CODEX).is_empty());
}

#[test]
fn reviewed_bottom_layers_collapse() {
    let mut file = FileLayers::new(START);
    file.agent_write(CLAUDE, "a\nB\nc\nd\ne\n");
    file.agent_write(CODEX, "a\nB\nc\nD\ne\n");
    file.accept(CLAUDE, &[0]).expect("pending");

    assert_eq!(file.collapse_reviewed(), [CLAUDE]);
    assert_eq!(
        file.layers()
            .iter()
            .map(|layer| layer.id)
            .collect::<Vec<_>>(),
        [CODEX]
    );
    file.reject(CODEX, &[0]).expect("pending");
    assert_eq!(file.current(), "a\nB\nc\nd\ne\n");
}

#[test]
fn a_person_editing_one_session_s_hunk_leaves_the_other_pending() {
    let mut file = FileLayers::new(START);
    file.agent_write(CLAUDE, "a\nB\nc\nd\ne\n");
    file.agent_write(CODEX, "a\nB\nc\nD\ne\n");
    file.human_edit("a\nB!\nc\nD\ne\n");

    assert_eq!(
        statuses(&file, CLAUDE),
        [ReviewStatus::Conflicted(Origin::Human)]
    );
    assert_eq!(statuses(&file, CODEX), [ReviewStatus::Pending]);
}

#[test]
fn a_recovered_layer_keeps_its_baseline_behind_a_conflict() {
    let mut file = FileLayers::new("a\nwritten while Moon was down\n");
    file.recover_layer(CLAUDE, "a\nb\n").expect("new layer");
    assert_eq!(
        statuses(&file, CLAUDE),
        [ReviewStatus::Conflicted(Origin::External)]
    );
    assert!(file.reject(CLAUDE, &[0]).is_err());
    file.resolve(CLAUDE, 0, Resolution::RestoreBaseline)
        .expect("conflicted hunk resolves");
    assert_eq!(file.current(), "a\nb\n");
    assert!(file.recover_layer(CLAUDE, "a\n").is_err());
}

#[test]
fn undo_restores_every_layer_and_refuses_after_a_later_edit() {
    let mut file = FileLayers::new(START);
    file.agent_write(CLAUDE, "a\nB\nc\nd\ne\n");
    file.agent_write(CODEX, "a\nB2\nc\nd\ne\n");
    let before = file.clone();
    let decision = file.reject(CODEX, &[0]).expect("pending");
    file.undo(&decision).expect("nothing changed since");
    assert_eq!(file, before);

    let decision = file.reject(CODEX, &[0]).expect("pending");
    file.human_edit("a\nB\nc\nd\ne\nlater\n");
    assert!(file.undo(&decision).is_err());
    assert!(file.current().contains("later"));
}

#[derive(Clone, Debug)]
pub(crate) enum Step {
    /// Rewrite the line at `position` (mod len) or insert one, as `layer`.
    AgentWrite {
        layer: u64,
        position: usize,
        insert: bool,
    },
    /// Append to an existing line instead of replacing it, as `layer`.
    AgentTouch {
        layer: u64,
        position: usize,
    },
    /// Rewrite, insert or delete a line, as a person.
    HumanEdit {
        position: usize,
        kind: u8,
    },
    Accept {
        layer: u64,
        index: usize,
    },
    Reject {
        layer: u64,
        index: usize,
    },
    Undo,
}

pub(crate) fn step(layers: u64) -> impl Strategy<Value = Step> {
    prop_oneof![
        (1..=layers, any::<usize>(), any::<bool>()).prop_map(|(layer, position, insert)| {
            Step::AgentWrite {
                layer,
                position,
                insert,
            }
        }),
        (1..=layers, any::<usize>())
            .prop_map(|(layer, position)| Step::AgentTouch { layer, position }),
        (any::<usize>(), 0..3u8).prop_map(|(position, kind)| Step::HumanEdit { position, kind }),
        (1..=layers, any::<usize>()).prop_map(|(layer, index)| Step::Accept { layer, index }),
        (1..=layers, any::<usize>()).prop_map(|(layer, index)| Step::Reject { layer, index }),
        Just(Step::Undo),
    ]
}

const PROPERTY_START: &str = "one\ntwo\nthree\nfour\nfive\nsix\n";

fn edited(text: &str, position: usize, kind: u8, line: &str) -> String {
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    let new_line = format!("{line}\n");
    match kind {
        _ if lines.is_empty() => lines.push(new_line),
        0 => {
            let at = position % (lines.len() + 1);
            lines.insert(at, new_line);
        }
        1 => {
            let at = position % lines.len();
            lines[at] = new_line;
        }
        _ => {
            lines.remove(position % lines.len());
        }
    }
    lines.concat()
}

pub(crate) struct Run {
    pub(crate) file: FileLayers,
    counter: usize,
    decisions: Vec<FileDecision>,
    /// Lines a person typed that an agent write has not since replaced.
    human_lines: Vec<String>,
}

impl Run {
    pub(crate) fn new() -> Self {
        Self {
            file: FileLayers::new(PROPERTY_START),
            counter: 0,
            decisions: Vec::new(),
            human_lines: Vec::new(),
        }
    }

    fn human_origin_count(&self, layer: LayerId) -> usize {
        self.file.review(layer).map_or(0, |review| {
            review
                .origins()
                .iter()
                .filter(|origin| **origin == Origin::Human)
                .count()
        })
    }

    fn forget_overwritten_human_lines(&mut self) {
        let current = self.file.current().to_owned();
        self.human_lines
            .retain(|line| current.contains(line.as_str()));
    }

    pub(crate) fn play(&mut self, step: &Step) {
        self.counter += 1;
        match *step {
            Step::AgentWrite {
                layer,
                position,
                insert,
            } => {
                let line = format!("agent-{}", self.counter);
                let content = edited(self.file.current(), position, u8::from(!insert), &line);
                self.file.agent_write(LayerId(layer), content);
                // The agent read the file first, so a person's line it overwrote was its choice.
                self.forget_overwritten_human_lines();
            }
            Step::AgentTouch { layer, position } => {
                let mut lines: Vec<String> = self
                    .file
                    .current()
                    .split_inclusive('\n')
                    .map(str::to_owned)
                    .collect();
                if !lines.is_empty() {
                    let at = position % lines.len();
                    lines[at] = lines[at].replace('\n', "!\n");
                    self.file.agent_write(LayerId(layer), lines.concat());
                }
            }
            Step::HumanEdit { position, kind } => {
                let line = format!("human-{}", self.counter);
                let content = edited(self.file.current(), position, kind, &line);
                self.file.human_edit(content);
                self.forget_overwritten_human_lines();
                if kind < 2 {
                    self.human_lines.push(line);
                }
            }
            Step::Accept { layer, index } => {
                let count = self.file.hunks(LayerId(layer)).len();
                if count > 0
                    && let Ok(decision) = self.file.accept(LayerId(layer), &[index % count])
                {
                    self.decisions.push(decision);
                }
            }
            Step::Reject { layer, index } => {
                let count = self.file.hunks(LayerId(layer)).len();
                let human_before = self.human_origin_count(LayerId(layer));
                if count > 0
                    && let Ok(decision) = self.file.reject(LayerId(layer), &[index % count])
                {
                    self.decisions.push(decision);
                }
                assert_eq!(
                    self.human_origin_count(LayerId(layer)),
                    human_before,
                    "reject removed a line a person wrote\n{:#?}",
                    self.file
                );
                for line in &self.human_lines {
                    assert!(
                        self.file.current().contains(line.as_str()),
                        "reject removed {line:?}\n{:#?}",
                        self.file
                    );
                }
            }
            Step::Undo => {
                if let Some(decision) = self.decisions.pop() {
                    self.file.undo(&decision).ok();
                }
            }
        }
    }

    /// I1: every line a person typed is still in C, or a decision that removed it can be undone,
    /// and undoing it brings the line back.
    fn check_no_human_loss(&self) {
        for line in &self.human_lines {
            let in_current = self.file.current().contains(line.as_str());
            let undoable = self.decisions.iter().any(|decision| {
                decision.before.current().contains(line.as_str()) && {
                    let mut replay = decision.after.clone();
                    replay.undo(decision).is_ok() && replay.current().contains(line.as_str())
                }
            });
            assert!(in_current || undoable, "lost {line:?}\n{:#?}", self.file);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 512,
        max_global_rejects: 8192,
        ..ProptestConfig::default()
    })]

    /// I1, with one session and with two sessions on the same file.
    #[test]
    fn human_text_is_never_lost(
        layers in 1..=2u64,
        steps in prop::collection::vec(step(2), 1..40),
    ) {
        let mut run = Run::new();
        for step in steps.iter().filter(|step| match step {
            Step::AgentWrite { layer, .. }
            | Step::AgentTouch { layer, .. }
            | Step::Accept { layer, .. }
            | Step::Reject { layer, .. } => *layer <= layers,
            Step::HumanEdit { .. } | Step::Undo => true,
        }) {
            run.play(step);
            run.check_no_human_loss();
        }
    }

    /// I2: with no human edits, rejecting everything returns C to the start. One session only:
    /// sessions that overwrite each other leave conflicts that need an explicit resolve
    /// (02a §1.5), which the layer tests cover case by case.
    #[test]
    fn reject_all_without_human_edits_restores_the_start(
        steps in prop::collection::vec(step(1), 1..40)
    ) {
        let mut run = Run::new();
        for step in steps.iter().filter(|step| {
            !matches!(step, Step::HumanEdit { .. } | Step::Accept { .. })
        }) {
            run.play(step);
        }
        let hunks = run.file.hunks(CLAUDE);
        if !hunks.is_empty() {
            prop_assert!(hunks.iter().all(|hunk| hunk.status == ReviewStatus::Pending));
            let all: Vec<usize> = (0..hunks.len()).collect();
            run.file.reject(CLAUDE, &all).expect("every hunk is pending");
        }
        prop_assert_eq!(run.file.current(), PROPERTY_START);
    }

    /// I3: accepting every hunk of a layer with no conflicts leaves its B == C.
    #[test]
    fn accept_all_makes_baseline_equal_current(steps in prop::collection::vec(step(1), 1..40)) {
        let mut run = Run::new();
        for step in &steps {
            run.play(step);
        }
        let hunks = run.file.hunks(CLAUDE);
        prop_assume!(hunks.iter().all(|hunk| hunk.status == ReviewStatus::Pending));
        prop_assume!(!hunks.is_empty());
        let all: Vec<usize> = (0..hunks.len()).collect();
        run.file.accept(CLAUDE, &all).expect("no conflicts");
        let review = run.file.review(CLAUDE).expect("layer exists");
        prop_assert_eq!(review.baseline(), review.current());
    }

    /// I4: a decision followed by its undo is the identity on every layer's (B, A, C).
    #[test]
    fn undo_reverts_a_decision(
        steps in prop::collection::vec(step(2), 1..40),
        reject in any::<bool>(),
        layer in 1..=2u64,
        index in any::<usize>(),
    ) {
        let mut run = Run::new();
        for step in &steps {
            run.play(step);
        }
        let layer = LayerId(layer);
        let pending: Vec<usize> = run
            .file
            .hunks(layer)
            .iter()
            .enumerate()
            .filter(|(_, hunk)| hunk.status == ReviewStatus::Pending)
            .map(|(position, _)| position)
            .collect();
        prop_assume!(!pending.is_empty());
        let target = pending[index % pending.len()];
        let before = run.file.clone();
        let decision = if reject {
            run.file.reject(layer, &[target]).expect("pending hunk rejects")
        } else {
            run.file.accept(layer, &[target]).expect("pending hunk accepts")
        };
        run.file.undo(&decision).expect("nothing changed since");
        prop_assert_eq!(run.file, before);
    }
}
