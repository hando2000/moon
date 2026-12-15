//! I5 and NFR-08: kill a real child process between the ledger's two phases, then recover.

use agent_changes_spike::ledger::{Hooks, Ledger, Recovery};
use agent_changes_spike::model::{FileReview, HunkStatus};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const BEFORE: &[u8] = b"fn a() {}\n";
const AFTER: &[u8] = b"fn a() { 1 }\n";

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "agent-changes-spike-{name}-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&directory).ok();
    std::fs::create_dir_all(&directory).expect("scratch directory");
    directory
}

/// Runs only inside the child process the tests below start. It does the work up to
/// `CRASH_POINT` and aborts, like `kill -9`: no destructors, no flush.
#[test]
fn crash_child() {
    let (Ok(directory), Ok(point)) = (std::env::var("CRASH_DIR"), std::env::var("CRASH_POINT"))
    else {
        return;
    };
    let directory = PathBuf::from(directory);
    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    let file = directory.join("lib.rs");
    match point.as_str() {
        "after_capture" => {
            ledger.capture_baseline(&file).expect("capture");
            std::fs::write(&file, AFTER).expect("agent write");
        }
        "before_write" => {
            ledger.begin(1, &file, BEFORE, AFTER).expect("begin");
        }
        "after_write" => {
            ledger.begin(1, &file, BEFORE, AFTER).expect("begin");
            std::fs::write(&file, AFTER).expect("write");
        }
        "review" => {
            let mut review = FileReview::new(REVIEW_START);
            for step in REVIEW_STEPS.iter().take(REVIEW_STEPS_BEFORE_CRASH) {
                play(&mut review, step);
                ledger.save_review("lib", &review).expect("save");
            }
        }
        "decision_before_write" | "decision_after_write" => {
            let (before, after) = pending_and_rejected();
            std::fs::write(&file, before.current()).expect("agent wrote the file");
            ledger.save_review("lib", &before).expect("save");
            ledger
                .begin_decision(7, "lib", &file, &before, &after)
                .expect("begin");
            if point == "decision_after_write" {
                std::fs::write(&file, after.current()).expect("write");
            }
        }
        "swap_over_edit" => {
            let (before, after) = pending_and_rejected();
            std::fs::write(&file, before.current()).expect("agent wrote the file");
            ledger.save_review("lib", &before).expect("save");
            let edited = file.clone();
            let hooks = Hooks {
                between_check_and_swap: Some(Box::new(move || {
                    std::fs::write(&edited, PERSON_EDIT).expect("person edits");
                })),
                abort_after_swap: true,
            };
            ledger
                .decide_with_hooks(7, "lib", &file, &before, &after, hooks)
                .expect("decide");
        }
        "decision_before_applied" => {
            let (before, after) = pending_and_rejected();
            std::fs::write(&file, before.current()).expect("agent wrote the file");
            ledger.save_review("lib", &before).expect("save");
            ledger
                .decide_without_completion(7, "lib", &file, &before, &after)
                .expect("decide");
        }
        other => panic!("unknown crash point {other}"),
    }
    std::process::abort();
}

// Moon's clippy.toml steers code to its async process wrappers; this standalone spike has no
// Moon dependencies and needs a plain blocking child it can watch die.
#[allow(clippy::disallowed_methods)]
fn crash_at(point: &str, directory: &Path) {
    let status = Command::new(std::env::current_exe().expect("test binary"))
        .args(["crash_child", "--exact", "--nocapture", "--test-threads=1"])
        .env("CRASH_DIR", directory)
        .env("CRASH_POINT", point)
        .status()
        .expect("child runs");
    assert!(!status.success(), "the child must die at {point}");
}

#[test]
fn baseline_survives_a_crash_right_after_the_agent_writes() {
    let directory = scratch("capture");
    std::fs::write(directory.join("lib.rs"), BEFORE).expect("seed");
    crash_at("after_capture", &directory);

    let blobs = std::fs::read_dir(directory.join("ledger/blobs")).expect("blob directory");
    let survived = blobs
        .filter_map(Result::ok)
        .any(|entry| std::fs::read(entry.path()).is_ok_and(|blob| blob == BEFORE));
    assert!(survived, "B must be on disk after the crash");
    assert_eq!(std::fs::read(directory.join("lib.rs")).expect("file"), AFTER);
    // No decision was open, so recovery has nothing to do.
    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    assert_eq!(ledger.recover().expect("recover"), []);
}

#[test]
fn crash_before_the_write_cancels_the_decision() {
    let directory = scratch("before-write");
    std::fs::write(directory.join("lib.rs"), BEFORE).expect("seed");
    crash_at("before_write", &directory);

    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    assert_eq!(ledger.recover().expect("recover"), [Recovery::Cancelled { id: 1 }]);
    assert_eq!(std::fs::read(directory.join("lib.rs")).expect("file"), BEFORE);
    // Recovery is idempotent.
    assert_eq!(ledger.recover().expect("recover again"), []);
}

#[test]
fn crash_after_the_write_completes_the_decision() {
    let directory = scratch("after-write");
    std::fs::write(directory.join("lib.rs"), BEFORE).expect("seed");
    crash_at("after_write", &directory);

    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    assert_eq!(ledger.recover().expect("recover"), [Recovery::Completed { id: 1 }]);
    assert_eq!(std::fs::read(directory.join("lib.rs")).expect("file"), AFTER);
    assert_eq!(ledger.recover().expect("recover again"), []);
}

#[test]
fn file_changed_after_the_crash_is_left_to_the_person() {
    let directory = scratch("conflict");
    std::fs::write(directory.join("lib.rs"), BEFORE).expect("seed");
    crash_at("before_write", &directory);
    std::fs::write(directory.join("lib.rs"), b"typed after restart\n").expect("edit");

    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    assert_eq!(ledger.recover().expect("recover"), [Recovery::Conflict { id: 1 }]);
    assert_eq!(
        std::fs::read(directory.join("lib.rs")).expect("file"),
        b"typed after restart\n"
    );
}

/// ADR-02 guesses one capture adds under 20 ms before the CLI may write. Prints the median for the
/// DESIGN.md table and fails only far above the guess.
#[test]
fn capture_baseline_cost() {
    let directory = scratch("timing");
    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    for size in [1_024, 100 * 1_024, 1_024 * 1_024] {
        let file = directory.join(format!("file-{size}"));
        let mut samples: Vec<Duration> = (0..15)
            .map(|round| {
                let content: Vec<u8> = (0..size).map(|index| ((index + round) % 251) as u8).collect();
                std::fs::write(&file, &content).expect("seed");
                let start = Instant::now();
                ledger.capture_baseline(&file).expect("capture");
                start.elapsed()
            })
            .collect();
        samples.sort();
        let median = samples[samples.len() / 2];
        eprintln!("capture_baseline {size} bytes: median {median:?}");
        assert!(median < Duration::from_millis(100), "{size} bytes took {median:?}");
    }
}

const REVIEW_START: &str = "one\ntwo\nthree\nfour\n";
const REVIEW_STEPS: [(&str, &str); 6] = [
    ("agent", "one\nTWO\nthree\nfour\n"),
    ("human", "one\nTWO\nmine\nthree\nfour\n"),
    ("agent", "one\nTWO\nmine\nthree\nFOUR\n"),
    ("reject_last", ""),
    ("human", "zero\none\nTWO\nmine\nthree\nfour\n"),
    ("agent", "zero\none\nTWO!\nmine\nthree\nfour\n"),
];
const REVIEW_STEPS_BEFORE_CRASH: usize = 5;

fn play(review: &mut FileReview, (kind, content): &(&str, &str)) {
    match *kind {
        "agent" => review.agent_write(*content),
        "human" => review.human_edit(*content),
        "reject_last" => {
            let last = review.hunks().len().checked_sub(1).expect("a hunk to reject");
            review.reject(last).expect("last hunk is pending");
        }
        other => panic!("unknown step {other}"),
    }
}

/// I5: after a crash, the review rebuilt from the ledger shows the same hunks, statuses and
/// line origins as the review that was running.
#[test]
fn review_state_survives_a_crash() {
    let directory = scratch("review");
    crash_at("review", &directory);

    let mut expected = FileReview::new(REVIEW_START);
    for step in REVIEW_STEPS.iter().take(REVIEW_STEPS_BEFORE_CRASH) {
        play(&mut expected, step);
    }
    let restored = Ledger::open(directory.join("ledger"))
        .expect("ledger")
        .load_review("lib")
        .expect("load");
    assert_eq!(restored.hunks(), expected.hunks());
    assert_eq!(restored.current(), expected.current());
    assert_eq!(restored.origins(), expected.origins());
    assert!(
        restored
            .hunks()
            .iter()
            .any(|hunk| hunk.status == HunkStatus::Conflicted),
        "the person's line must still block a blind decision after restart"
    );
}

/// Review G02-1, item 2: writing a file never touches another file next to it, whatever its name.
#[test]
fn apply_leaves_neighbour_files_alone() {
    let directory = scratch("neighbours");
    let file = directory.join("file.rs");
    std::fs::write(&file, BEFORE).expect("seed");
    for neighbour in ["file.moon-tmp", "file.rs.moon-tmp", ".file.rs.moon-tmp"] {
        std::fs::write(directory.join(neighbour), b"precious").expect("neighbour");
    }
    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    ledger.apply(1, &file, BEFORE, AFTER).expect("apply");

    assert_eq!(std::fs::read(&file).expect("file"), AFTER);
    for neighbour in ["file.moon-tmp", "file.rs.moon-tmp", ".file.rs.moon-tmp"] {
        assert_eq!(
            std::fs::read(directory.join(neighbour)).expect("neighbour kept"),
            b"precious",
            "{neighbour}"
        );
    }
    let leftovers = std::fs::read_dir(&directory)
        .expect("list")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains("moon-tmp-"))
        .count();
    assert_eq!(leftovers, 0, "temporary files must be renamed away");
}

#[test]
fn torn_last_log_line_is_dropped_and_logging_continues() {
    let directory = scratch("torn");
    let file = directory.join("lib.rs");
    std::fs::write(&file, BEFORE).expect("seed");
    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    ledger.begin(1, &file, BEFORE, AFTER).expect("begin");
    let log = directory.join("ledger/decisions.jsonl");
    let mut torn = std::fs::read(&log).expect("log");
    torn.extend_from_slice(br#"{"id":1,"sta"#);
    std::fs::write(&log, torn).expect("tear");

    assert_eq!(ledger.recover().expect("recover"), [Recovery::Cancelled { id: 1 }]);
    let log = std::fs::read_to_string(&log).expect("log");
    assert!(log.lines().all(|line| serde_json::from_str::<serde_json::Value>(line).is_ok()));
}

fn pending_and_rejected() -> (FileReview, FileReview) {
    let mut before = FileReview::new("fn a() {}\nfn b() {}\n");
    before.agent_write("fn a() { 1 }\nfn b() {}\n");
    let mut after = before.clone();
    after.reject(0).expect("pending hunk rejects");
    (before, after)
}

/// Review G02-2, item 2: a crash inside a decision leaves the file and the saved review in step.
#[test]
fn review_follows_the_file_after_a_crash_inside_a_decision() {
    for (point, expected_outcome) in [
        ("decision_before_write", Recovery::Cancelled { id: 7 }),
        ("decision_after_write", Recovery::Completed { id: 7 }),
        ("decision_before_applied", Recovery::Completed { id: 7 }),
    ] {
        let directory = scratch(point);
        crash_at(point, &directory);
        let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
        assert_eq!(ledger.recover().expect("recover"), std::slice::from_ref(&expected_outcome));

        let on_disk = std::fs::read_to_string(directory.join("lib.rs")).expect("file");
        let review = ledger.load_review("lib").expect("load");
        assert_eq!(review.current(), on_disk, "{point}");
        let (before, after) = pending_and_rejected();
        let expected = match expected_outcome {
            Recovery::Cancelled { .. } => before,
            _ => after,
        };
        assert_eq!(review.hunks(), expected.hunks(), "{point}");
        assert_eq!(ledger.recover().expect("recover again"), [], "{point}");
        let again = ledger.load_review("lib").expect("load again");
        assert_eq!(again.current(), review.current(), "{point}");
        assert_eq!(again.origins(), review.origins(), "{point}");
    }
}

#[test]
fn person_edit_after_a_crash_inside_a_decision_is_kept_as_theirs() {
    let directory = scratch("decision-conflict");
    crash_at("decision_before_write", &directory);
    std::fs::write(directory.join("lib.rs"), "fn a() { 1 } // mine\nfn b() {}\n").expect("edit");

    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    assert_eq!(ledger.recover().expect("recover"), [Recovery::Conflict { id: 7 }]);
    let mut review = ledger.load_review("lib").expect("load");
    assert_eq!(review.current(), "fn a() { 1 } // mine\nfn b() {}\n");
    assert_eq!(review.hunks()[0].status, HunkStatus::Conflicted);
    assert!(review.reject(0).is_err());
}

/// Review G02-3, item 1: a person's edit that lands after the decision was built is never
/// overwritten.
#[test]
fn decision_refuses_to_overwrite_a_newer_person_edit() {
    let directory = scratch("newer-edit");
    let file = directory.join("lib.rs");
    let (before, after) = pending_and_rejected();
    std::fs::write(&file, before.current()).expect("agent wrote the file");
    std::fs::write(&file, "fn a() { 1 }\nfn b() {}\n// HUMAN\n").expect("person edits");

    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    assert!(ledger.decide(9, "lib", &file, &before, &after).is_err());
    assert_eq!(
        std::fs::read_to_string(&file).expect("file"),
        "fn a() { 1 }\nfn b() {}\n// HUMAN\n"
    );
    // The entry was closed as a conflict, so there is nothing left to recover.
    assert_eq!(ledger.recover().expect("recover"), []);
}

#[test]
fn recovery_is_idempotent_after_a_crash_before_applied() {
    let directory = scratch("idempotent");
    crash_at("decision_before_applied", &directory);
    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    assert_eq!(ledger.recover().expect("recover"), [Recovery::Completed { id: 7 }]);
    let first = ledger.load_review("lib").expect("load");
    assert_eq!(ledger.recover().expect("recover again"), []);
    let second = ledger.load_review("lib").expect("load again");
    assert_eq!(first.hunks(), second.hunks());
    assert_eq!(first.current(), std::fs::read_to_string(directory.join("lib.rs")).expect("file"));
    assert_eq!(first.origins(), second.origins());
}

const PERSON_EDIT: &str = "fn a() { 1 }\nfn b() {}\n// HUMAN\n";

/// Review G02-4, item 1: the person edits after the check, and Moon dies right after swapping.
/// Their text sits in the logged temporary file; recovery puts it back and the review sees it.
#[test]
fn crash_right_after_swapping_over_a_person_edit_puts_it_back() {
    let directory = scratch("swap-over-edit");
    crash_at("swap_over_edit", &directory);

    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    assert_eq!(ledger.recover().expect("recover"), [Recovery::Conflict { id: 7 }]);
    assert_eq!(
        std::fs::read_to_string(directory.join("lib.rs")).expect("file"),
        PERSON_EDIT
    );
    let mut review = ledger.load_review("lib").expect("load");
    assert_eq!(review.current(), PERSON_EDIT);
    // Rejecting every agent change afterwards still keeps the person's line.
    while let Some(index) = review
        .hunks()
        .iter()
        .position(|hunk| hunk.status == agent_changes_spike::model::HunkStatus::Pending)
    {
        review.reject(index).expect("pending hunk rejects");
    }
    assert!(review.current().contains("HUMAN"));
    let leftovers = std::fs::read_dir(&directory)
        .expect("list")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains("moon-tmp-"))
        .count();
    assert_eq!(leftovers, 0);
    assert_eq!(ledger.recover().expect("recover again"), []);
}

/// The same edit without a crash: the swap is undone at once and nothing is lost.
#[test]
fn edit_between_check_and_swap_is_swapped_back() {
    let directory = scratch("swap-back");
    let file = directory.join("lib.rs");
    let (before, after) = pending_and_rejected();
    std::fs::write(&file, before.current()).expect("agent wrote the file");
    let edited = file.clone();
    let hooks = Hooks {
        between_check_and_swap: Some(Box::new(move || {
            std::fs::write(&edited, PERSON_EDIT).expect("person edits");
        })),
        abort_after_swap: false,
    };
    let ledger = Ledger::open(directory.join("ledger")).expect("ledger");
    assert!(
        ledger
            .decide_with_hooks(8, "lib", &file, &before, &after, hooks)
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&file).expect("file"), PERSON_EDIT);
    assert_eq!(ledger.recover().expect("recover"), []);
}
