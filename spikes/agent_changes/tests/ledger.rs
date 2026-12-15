//! I5 and NFR-08: kill a real child process between the ledger's two phases, then recover.

use agent_changes_spike::ledger::{Ledger, Recovery};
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
