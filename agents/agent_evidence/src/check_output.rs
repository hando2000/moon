use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use agent_spi::SandboxOutput;
use regex::Regex;

/// Enough to show the last failure, and small enough to send to an agent.
const TAIL_BYTES: usize = 4000;

/// Why a check says nothing about the code. It must never count as a failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Unrunnable {
    TimedOut,
    /// A program the command needs is not installed, or the command is misspelled.
    MissingProgram,
    /// It wanted the network, which the sandbox does not give it.
    NeedsNetwork,
    NoTests,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CheckStatus {
    Passed,
    Failed,
    CouldNotRun(Unrunnable),
}

/// Where a compiler said something is wrong.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct BuildError {
    /// As printed, which is relative to the project for the tools Moon reads.
    pub path: PathBuf,
    /// Counted from 0.
    pub row: u32,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckReport {
    pub status: CheckStatus,
    /// Names of failed tests, sorted.
    pub failed_tests: Vec<String>,
    pub build_errors: Vec<BuildError>,
    /// `None` when the tool did not say.
    pub passed_tests: Option<usize>,
    pub output_tail: String,
    pub duration: Duration,
}

impl CheckReport {
    /// It failed before any test could, so nothing is known about what the tests think.
    pub fn build_is_broken(&self) -> bool {
        self.status == CheckStatus::Failed && self.failed_tests.is_empty()
    }
}

/// A pattern here is a constant, so one that does not compile is a mistake the tests catch.
/// Nothing matches it until then.
fn pattern(source: &str) -> Option<Regex> {
    match Regex::new(source) {
        Ok(regex) => Some(regex),
        Err(error) => {
            log::error!("reading check output with {source}: {error}");
            None
        }
    }
}

static ESCAPES: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"\x1b\[[0-9;]*[A-Za-z]"));

/// How test runners name a test that failed: Cargo, nextest, pytest, Go, and Jest or Vitest.
static FAILED_TESTS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"^test (\S+)(?: - should panic)? \.\.\. FAILED$",
        r"^\s+FAIL \[\s*[\d.]+s\] \S+ (\S+)$",
        r"^FAILED (\S+::\S+)",
        r"^\s*--- FAIL: (\S+) \(",
        r"^\s+[✕×] (.+?)(?: \(?\d+ ?ms\)?)?$",
    ]
    .into_iter()
    .filter_map(pattern)
    .collect()
});

static PASSED_TESTS: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"(\d+) passed"));
static RUST_ERROR: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"^error(?:\[E\d+\])?: (.+)$"));
static RUST_PLACE: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"^\s*(?:-->|:::) (.+?):(\d+):\d+$"));
/// Go and most C-like tools, then `tsc`.
static OTHER_ERRORS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"^(?:\./)?([^\s:]+\.\w+):(\d+):\d+: (?:error: )?(.+)$",
        r"^([^\s(]+\.\w+)\((\d+),\d+\): error (.+)$",
    ]
    .into_iter()
    .filter_map(pattern)
    .collect()
});

const NETWORK_ERRORS: &[&str] = &[
    "--offline was specified",
    "Could not resolve host",
    "Temporary failure in name resolution",
    "getaddrinfo ENOTFOUND",
    "EAI_AGAIN",
    "Network is unreachable",
    "network is unreachable",
    "dial tcp: lookup",
];

fn row(line: &str) -> Option<u32> {
    line.parse::<u32>().ok()?.checked_sub(1)
}

fn build_errors(text: &str) -> Vec<BuildError> {
    let mut errors = BTreeSet::new();
    let mut message: Option<&str> = None;
    for line in text.lines() {
        if let Some(found) = RUST_ERROR.as_ref().and_then(|regex| regex.captures(line)) {
            message = found.get(1).map(|message| message.as_str());
        } else if line.trim().is_empty() || line.starts_with("warning") {
            message = None;
        } else if let Some(message) = message
            && let Some(place) = RUST_PLACE.as_ref().and_then(|regex| regex.captures(line))
            && let (Some(path), Some(row)) = (place.get(1), place.get(2))
            && let Some(row) = self::row(row.as_str())
        {
            errors.insert(BuildError {
                path: path.as_str().into(),
                row,
                message: message.to_owned(),
            });
        } else if let Some(found) = OTHER_ERRORS.iter().find_map(|regex| regex.captures(line))
            && let (Some(path), Some(row), Some(message)) =
                (found.get(1), found.get(2), found.get(3))
            && let Some(row) = self::row(row.as_str())
        {
            errors.insert(BuildError {
                path: Path::new(path.as_str()).to_path_buf(),
                row,
                message: message.as_str().to_owned(),
            });
        }
    }
    errors.into_iter().collect()
}

fn passed_tests(text: &str) -> Option<usize> {
    let counts: Vec<usize> = text
        .lines()
        // Jest and Vitest also count the files.
        .filter(|line| {
            let line = line.trim_start();
            !line.starts_with("Test Suites") && !line.starts_with("Test Files")
        })
        .filter_map(|line| {
            PASSED_TESTS
                .as_ref()?
                .captures(line)?
                .get(1)?
                .as_str()
                .parse()
                .ok()
        })
        .collect();
    (!counts.is_empty()).then(|| counts.iter().sum())
}

fn tail(text: &str) -> String {
    let text = text.trim_end();
    let mut start = text.len().saturating_sub(TAIL_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text.get(start..).unwrap_or_default().to_owned()
}

pub fn read_check(output: &SandboxOutput, duration: Duration) -> CheckReport {
    let mut text = String::from_utf8_lossy(&output.stderr).into_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    // Last, because this is where test runners name what failed.
    text.push_str(&String::from_utf8_lossy(&output.stdout));
    if let Some(escapes) = ESCAPES.as_ref() {
        text = escapes.replace_all(&text, "").into_owned();
    }
    let failed_tests: BTreeSet<String> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim_end();
            let found = FAILED_TESTS.iter().find_map(|regex| regex.captures(line))?;
            Some(found.get(1)?.as_str().to_owned())
        })
        .collect();
    let passed_tests = passed_tests(&text);
    let status = match output.exit_code {
        None => CheckStatus::CouldNotRun(Unrunnable::TimedOut),
        Some(0) if passed_tests == Some(0) => CheckStatus::CouldNotRun(Unrunnable::NoTests),
        Some(0) => CheckStatus::Passed,
        Some(126 | 127) => CheckStatus::CouldNotRun(Unrunnable::MissingProgram),
        Some(_)
            if failed_tests.is_empty()
                && NETWORK_ERRORS.iter().any(|error| text.contains(error)) =>
        {
            CheckStatus::CouldNotRun(Unrunnable::NeedsNetwork)
        }
        Some(_) => CheckStatus::Failed,
    };
    CheckReport {
        build_errors: if status == CheckStatus::Failed {
            build_errors(&text)
        } else {
            Vec::new()
        },
        status,
        failed_tests: failed_tests.into_iter().collect(),
        passed_tests,
        output_tail: tail(&text),
        duration,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(exit_code: Option<i32>, stdout: &str, stderr: &str) -> CheckReport {
        let output = SandboxOutput {
            exit_code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        read_check(&output, Duration::ZERO)
    }

    #[test]
    fn failed_tests_are_named_the_way_each_runner_prints_them() {
        for (output, name) in [
            ("test client::retries ... FAILED", "client::retries"),
            (
                "        FAIL [   0.005s] http_client client::retries",
                "client::retries",
            ),
            (
                "FAILED tests/test_client.py::test_retries - assert 1 == 2",
                "tests/test_client.py::test_retries",
            ),
            ("--- FAIL: TestRetries (0.00s)", "TestRetries"),
            ("    ✕ retries twice (5 ms)", "retries twice"),
            ("   × retries twice 5ms", "retries twice"),
            ("\u{1b}[31mtest colored ... FAILED\u{1b}[0m", "colored"),
        ] {
            let report = read(Some(1), output, "");
            assert_eq!(report.failed_tests, [name], "{output}");
            assert!(!report.build_is_broken());
        }
    }

    #[test]
    fn a_broken_build_says_where() {
        let report = read(
            Some(101),
            "",
            "warning: unused\n  --> src/a.rs:9:1\n\nerror[E0425]: cannot find value `x`\n  --> src/b.rs:12:5\n   |\n\nerror: could not compile `b`\n",
        );
        assert!(report.build_is_broken());
        assert_eq!(
            report.build_errors,
            [BuildError {
                path: "src/b.rs".into(),
                row: 11,
                message: "cannot find value `x`".into(),
            }]
        );
        let go = read(Some(1), "", "./main.go:3:2: undefined: retry\n");
        assert_eq!(go.build_errors[0].path, Path::new("main.go"));
        let tsc = read(Some(2), "src/a.ts(3,5): error TS2304: Cannot find\n", "");
        assert_eq!(tsc.build_errors[0].row, 2);
    }

    #[test]
    fn a_check_that_cannot_run_is_not_a_failure() {
        let unrunnable = |report: CheckReport| match report.status {
            CheckStatus::CouldNotRun(reason) => reason,
            status => panic!("{status:?}"),
        };
        assert_eq!(unrunnable(read(None, "", "")), Unrunnable::TimedOut);
        assert_eq!(
            unrunnable(read(Some(127), "", "sh: pytest: not found")),
            Unrunnable::MissingProgram
        );
        assert_eq!(
            unrunnable(read(Some(101), "", "but --offline was specified")),
            Unrunnable::NeedsNetwork
        );
        let empty = "running 0 tests\ntest result: ok. 0 passed; 0 failed;";
        assert_eq!(unrunnable(read(Some(0), empty, "")), Unrunnable::NoTests);
        let two = "test result: ok. 3 passed; 0 failed\ntest result: ok. 4 passed; 0 failed\n";
        assert_eq!(read(Some(0), two, "").passed_tests, Some(7));
        assert_eq!(read(Some(0), "", "").status, CheckStatus::Passed);
    }
}
