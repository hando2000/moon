//! 02a §1.12 invariants on the (B, A, C) model, under random agent writes, human edits,
//! accepts, rejects and undos.

use agent_changes_spike::model::{FileReview, HunkStatus};
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Step {
    /// Rewrite the line at `position` (mod len) or insert one, as the agent.
    AgentWrite { position: usize, insert: bool },
    /// Rewrite the line at `position` (mod len) or insert one, as a person.
    HumanEdit { position: usize, insert: bool },
    /// The agent appends to an existing line instead of replacing it (review G02-2, item 1).
    AgentTouch { position: usize },
    Accept(usize),
    Reject(usize),
    Undo,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        (any::<usize>(), any::<bool>())
            .prop_map(|(position, insert)| Step::AgentWrite { position, insert }),
        (any::<usize>(), any::<bool>())
            .prop_map(|(position, insert)| Step::HumanEdit { position, insert }),
        any::<usize>().prop_map(|position| Step::AgentTouch { position }),
        any::<usize>().prop_map(Step::Accept),
        any::<usize>().prop_map(Step::Reject),
        Just(Step::Undo),
    ]
}

const START: &str = "one\ntwo\nthree\nfour\nfive\nsix\n";

fn edited(text: &str, position: usize, insert: bool, line: &str) -> String {
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    let new_line = format!("{line}\n");
    if insert || lines.is_empty() {
        let at = position % (lines.len() + 1);
        lines.insert(at, new_line);
    } else {
        let at = position % lines.len();
        lines[at] = new_line;
    }
    lines.concat()
}

struct Run {
    review: FileReview,
    counter: usize,
    /// Lines a person typed that an agent write has not since replaced.
    human_lines: Vec<String>,
}

impl Run {
    fn new() -> Self {
        Self {
            review: FileReview::new(START),
            counter: 0,
            human_lines: Vec::new(),
        }
    }

    fn play(&mut self, step: &Step) {
        self.counter += 1;
        match *step {
            Step::AgentWrite { position, insert } => {
                let line = format!("agent-{}", self.counter);
                let content = edited(self.review.current(), position, insert, &line);
                self.review.agent_write(content);
                // The agent read the file, so a human line it overwrote was its choice.
                let current = self.review.current().to_owned();
                self.human_lines.retain(|line| current.contains(line.as_str()));
            }
            Step::AgentTouch { position } => {
                let mut lines: Vec<String> = self
                    .review
                    .current()
                    .split_inclusive('\n')
                    .map(str::to_owned)
                    .collect();
                if !lines.is_empty() {
                    let at = position % lines.len();
                    lines[at] = lines[at].replace('\n', "!\n");
                    self.review.agent_write(lines.concat());
                }
            }
            Step::HumanEdit { position, insert } => {
                let line = format!("human-{}", self.counter);
                let content = edited(self.review.current(), position, insert, &line);
                self.review.human_edit(content);
                let current = self.review.current().to_owned();
                self.human_lines.retain(|line| current.contains(line.as_str()));
                self.human_lines.push(line);
            }
            Step::Accept(index) => {
                let count = self.review.hunks().len();
                if count > 0 {
                    self.review.accept(index % count).ok();
                }
            }
            Step::Reject(index) => {
                let count = self.review.hunks().len();
                let human_before = self.human_origin_count();
                if count > 0 {
                    self.review.reject(index % count).ok();
                }
                assert_eq!(
                    self.human_origin_count(),
                    human_before,
                    "reject removed a line a person wrote\n{:#?}",
                    self.review
                );
                // Stronger than I1 (finding 2): Reject alone never removes a line a person typed,
                // even one inside an agent hunk that the agent later rewrote around.
                for line in &self.human_lines {
                    assert!(
                        self.review.current().contains(line.as_str()),
                        "reject removed {line:?}\n{:#?}",
                        self.review
                    );
                }
            }
            Step::Undo => {
                self.review.undo_last().ok();
            }
        }
    }

    fn human_origin_count(&self) -> usize {
        self.review
            .origins()
            .iter()
            .filter(|origin| **origin == agent_changes_spike::model::Origin::Human)
            .count()
    }

    /// I1: every line a person typed is still in C, or a decision that removed it can be undone.
    fn check_no_human_loss(&self) {
        for line in &self.human_lines {
            let alive = self.review.current().contains(line.as_str())
                || self
                    .review
                    .decisions()
                    .iter()
                    .any(|decision| decision.current_before().contains(line.as_str()));
            assert!(alive, "lost {line:?}\n{:#?}", self.review);
        }
    }
}

proptest! {
    // Partial-line edits make conflicts common, so the tests that need a conflict-free run skip
    // more cases; allow for that.
    #![proptest_config(ProptestConfig { cases: 512, max_global_rejects: 8192, ..ProptestConfig::default() })]

    #[test]
    fn human_text_is_never_lost(steps in prop::collection::vec(step(), 1..40)) {
        let mut run = Run::new();
        for step in &steps {
            run.play(step);
            run.check_no_human_loss();
        }
    }

    /// I2: with no human edits, rejecting everything returns C to the original B.
    #[test]
    fn reject_all_without_human_edits_restores_the_start(
        steps in prop::collection::vec(step(), 1..40)
    ) {
        let mut run = Run::new();
        for step in steps.iter().filter(|step| !matches!(step, Step::HumanEdit { .. } | Step::Accept(_))) {
            run.play(step);
        }
        while !run.review.hunks().is_empty() {
            run.review.reject(0).expect("every hunk is pending without human edits");
        }
        prop_assert_eq!(run.review.current(), START);
    }

    /// I3: accepting every hunk when none is conflicted leaves B == C.
    #[test]
    fn accept_all_makes_baseline_equal_current(steps in prop::collection::vec(step(), 1..40)) {
        let mut run = Run::new();
        for step in &steps {
            run.play(step);
        }
        let conflicted = run
            .review
            .hunks()
            .iter()
            .any(|hunk| hunk.status == HunkStatus::Conflicted);
        prop_assume!(!conflicted);
        while !run.review.hunks().is_empty() {
            run.review.accept(0).expect("no conflicts");
        }
        prop_assert_eq!(run.review.baseline(), run.review.current());
    }

    /// I4: a decision followed by its undo is the identity on (B, A, C).
    #[test]
    fn undo_reverts_a_decision(
        steps in prop::collection::vec(step(), 1..40),
        reject in any::<bool>(),
        index in any::<usize>(),
    ) {
        let mut run = Run::new();
        for step in &steps {
            run.play(step);
        }
        let pending: Vec<usize> = run
            .review
            .hunks()
            .iter()
            .enumerate()
            .filter(|(_, hunk)| hunk.status == HunkStatus::Pending)
            .map(|(position, _)| position)
            .collect();
        prop_assume!(!pending.is_empty());
        let target = pending[index % pending.len()];
        let before = (
            run.review.baseline().to_owned(),
            run.review.agent().to_owned(),
            run.review.current().to_owned(),
        );
        if reject {
            run.review.reject(target).expect("pending hunk rejects");
        } else {
            run.review.accept(target).expect("pending hunk accepts");
        }
        run.review.undo_last().expect("nothing changed since");
        prop_assert_eq!(
            (
                run.review.baseline().to_owned(),
                run.review.agent().to_owned(),
                run.review.current().to_owned()
            ),
            before
        );
    }
}
