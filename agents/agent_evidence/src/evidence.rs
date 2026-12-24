use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use agent_changes::HunkId;
use anyhow::Result;

use crate::{BuildError, CheckReport, CheckStatus, Overlay, Runner, Unrunnable};

/// How many times to leave more changes out until the project builds again.
const CLUSTER_ROUNDS: usize = 6;

/// Who wrote a test that noticed a change was gone. An agent that misunderstood the task can put
/// the same mistake in the code and in its test.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum TestAuthor {
    SameTurn,
    Earlier,
    /// In a file the person locked.
    Person,
}

/// What happened when Moon left one change out and ran the check. It says whether anything
/// notices the change, not whether the change is right or needed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HunkEvidence {
    /// These tests failed without it. `with` also had to go for the project to build.
    Guarded {
        tests: Vec<String>,
        with: Vec<HunkId>,
    },
    /// Everything still passed without it.
    Unproven {
        passed_tests: Option<usize>,
        with: Vec<HunkId>,
    },
    /// The project does not build without it, and leaving related changes out did not help.
    NeededToBuild {
        with: Vec<HunkId>,
        error: String,
    },
    /// A comment, blank lines or a test, so running the tests without it would say nothing.
    NothingToRun,
    /// The time set aside for this ran out.
    NotTried,
    CouldNotRun(Unrunnable),
}

impl HunkEvidence {
    /// Changes that have to go together with this one.
    pub fn with(&self) -> &[HunkId] {
        match self {
            Self::Guarded { with, .. }
            | Self::Unproven { with, .. }
            | Self::NeededToBuild { with, .. } => with,
            Self::NothingToRun | Self::NotTried | Self::CouldNotRun(_) => &[],
        }
    }
}

/// Where a change is in the project's current files.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangePlace {
    pub id: HunkId,
    /// Relative to the project.
    pub path: PathBuf,
    /// Its lines in the current file.
    pub rows: Range<u32>,
    /// How many lines rejecting it brings back.
    pub rows_before: u32,
}

/// The changes a compiler complained about when `removed` were left out.
fn blamed(errors: &[BuildError], removed: &[HunkId], places: &[ChangePlace]) -> Vec<HunkId> {
    let mut blamed = Vec::new();
    for error in errors {
        let mut in_file: Vec<&ChangePlace> = places
            .iter()
            .filter(|place| place.path == error.path || error.path.ends_with(&place.path))
            .collect();
        in_file.sort_by_key(|place| place.rows.start);
        // Lines above moved when changes were left out.
        let mut shift = 0i64;
        for place in in_file {
            let length = i64::from(place.rows.end - place.rows.start);
            if removed.contains(&place.id) {
                shift += i64::from(place.rows_before) - length;
                continue;
            }
            let start = i64::from(place.rows.start) + shift;
            if (start..start + length.max(1)).contains(&i64::from(error.row))
                && !blamed.contains(&place.id)
            {
                blamed.push(place.id);
            }
        }
    }
    blamed
}

/// Leaves `id` out of the copy and checks it. When the build breaks, the changes the compiler
/// points at are left out too, until it builds or nothing more can be learned. The copy must hold
/// the project as it is, and holds it again afterwards.
pub async fn try_without(
    runner: &Runner,
    id: HunkId,
    places: &[ChangePlace],
    deadline: Instant,
    without: &mut dyn FnMut(&[HunkId]) -> Result<Overlay>,
) -> Result<HunkEvidence> {
    let mut removed = vec![id];
    let mut needed: Option<String> = None;
    let mut related = Vec::new();
    for _ in 0..CLUSTER_ROUNDS {
        if deadline.saturating_duration_since(Instant::now()) == Duration::ZERO {
            break;
        }
        let files = match without(&removed) {
            Ok(files) => files,
            // Someone else's edit is on top of a related change, so it cannot be left out.
            Err(_) if needed.is_some() => break,
            Err(error) => return Err(error),
        };
        let CheckReport {
            status,
            failed_tests,
            build_errors,
            passed_tests,
            output_tail,
            ..
        } = runner.check_with(files).await?;
        let with: Vec<HunkId> = removed.iter().skip(1).copied().collect();
        match status {
            CheckStatus::CouldNotRun(reason) => {
                return Ok(HunkEvidence::CouldNotRun(reason));
            }
            CheckStatus::Passed => return Ok(HunkEvidence::Unproven { passed_tests, with }),
            CheckStatus::Failed if !failed_tests.is_empty() => {
                return Ok(HunkEvidence::Guarded {
                    tests: failed_tests,
                    with,
                });
            }
            CheckStatus::Failed => {}
        }
        needed.get_or_insert_with(|| {
            build_errors.first().map_or_else(
                || output_tail.lines().last().unwrap_or_default().to_owned(),
                |error| error.message.clone(),
            )
        });
        let more: Vec<HunkId> = blamed(&build_errors, &removed, places)
            .into_iter()
            .filter(|other| !removed.contains(other))
            .collect();
        if more.is_empty() {
            break;
        }
        related.extend(more.iter().copied());
        removed.extend(more);
    }
    Ok(match needed {
        Some(error) => HunkEvidence::NeededToBuild {
            with: related,
            error,
        },
        None => HunkEvidence::NotTried,
    })
}

/// Who wrote the test called `name`, going by where its definition is. `added` is the text the
/// turn added, `locked` the person's locked files.
pub(crate) fn author(name: &str, added: &[String], locked: &[String]) -> TestAuthor {
    let short = name
        .rsplit("::")
        .next()
        .unwrap_or(name)
        .split(['[', '/'])
        .next()
        .unwrap_or(name);
    let defines = |files: &[String]| {
        files.iter().any(|text| {
            text.lines().any(|line| {
                let Some(at) = line.find(short) else {
                    return false;
                };
                let before = line.get(..at).unwrap_or_default().trim_end();
                let after = line.get(at + short.len()..).unwrap_or_default();
                let declared = ["fn", "def", "func", "function"]
                    .iter()
                    .any(|word| before.ends_with(word))
                    || before.ends_with(['"', '\'', '`']);
                declared && !after.starts_with(|next: char| next.is_alphanumeric() || next == '_')
            })
        })
    };
    if defines(locked) {
        TestAuthor::Person
    } else if defines(added) {
        TestAuthor::SameTurn
    } else {
        TestAuthor::Earlier
    }
}

impl TestAuthor {
    /// The strongest author among the tests that noticed a change.
    pub fn strongest(tests: &[String], added: &[String], locked: &[String]) -> Option<Self> {
        tests.iter().map(|test| author(test, added, locked)).max()
    }
}

impl ChangePlace {
    pub fn new(id: HunkId, path: &Path, start: u32, before: &str, after: &str) -> Self {
        Self {
            id,
            path: path.to_path_buf(),
            rows: start..start + after.lines().count() as u32,
            rows_before: before.lines().count() as u32,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use collections::HashMap;

    use super::*;
    use crate::verification::tests::{SUITE, project, unconfined};

    const LATER: Duration = Duration::from_secs(60);

    /// A change per line of `code.txt`; leaving one out drops its line.
    fn try_line(code: &str, tests: &str, line: u64, timeout: Duration) -> HunkEvidence {
        smol::block_on(async {
            let (_directory, _, runner) = project(code, tests, SUITE, unconfined());
            runner.sync(Overlay::new()).await.expect("sync");
            let lines: Vec<&str> = code.lines().collect();
            let places: Vec<_> = (0..lines.len() as u64)
                .map(|row| {
                    ChangePlace::new(HunkId(row), Path::new("code.txt"), row as u32, "", "x\n")
                })
                .collect();
            let mut without = |removed: &[HunkId]| {
                let text: String = lines
                    .iter()
                    .enumerate()
                    .filter(|(row, _)| !removed.contains(&HunkId(*row as u64)))
                    // `needs:x` stops building once `x` is gone.
                    .map(|(_, line)| match line.strip_prefix("needs:") {
                        Some(needed)
                            if removed
                                .iter()
                                .any(|id| lines.get(id.0 as usize) == Some(&needed)) =>
                        {
                            "broken\n".to_owned()
                        }
                        _ => format!("{line}\n"),
                    })
                    .collect();
                Ok([("code.txt".into(), Some(text))].into_iter().collect())
            };
            let evidence = try_without(
                &runner,
                HunkId(line),
                &places,
                Instant::now() + timeout,
                &mut without,
            )
            .await
            .expect("evidence");
            let copy = std::fs::read_to_string(runner.copy().root().join("code.txt"));
            assert_eq!(copy.expect("copy"), code, "the copy is put back");
            evidence
        })
    }

    #[test]
    fn a_change_is_guarded_when_a_test_fails_without_it() {
        assert_eq!(
            try_line("retry\nlogging\n", "retry\n", 0, LATER),
            HunkEvidence::Guarded {
                tests: vec!["retry".into()],
                with: Vec::new()
            }
        );
        assert_eq!(
            try_line("retry\nlogging\n", "retry\n", 1, LATER),
            HunkEvidence::Unproven {
                passed_tests: Some(1),
                with: Vec::new()
            }
        );
        assert_eq!(
            try_line("retry\n", "retry\n", 0, Duration::ZERO),
            HunkEvidence::NotTried
        );
    }

    #[test]
    fn changes_that_depend_on_each_other_are_tried_together() {
        assert_eq!(
            try_line("field\nother\nneeds:field\n", "field\n", 0, LATER),
            HunkEvidence::Guarded {
                tests: vec!["field".into()],
                with: vec![HunkId(2)]
            }
        );
        assert_eq!(
            try_line("field\nother\nneeds:field\n", "other\n", 0, LATER),
            HunkEvidence::Unproven {
                passed_tests: Some(1),
                with: vec![HunkId(2)]
            }
        );
    }

    #[test]
    fn errors_are_traced_to_changes_after_lines_moved() {
        let place = |id, start, before, after| {
            ChangePlace::new(HunkId(id), Path::new("src/a.rs"), start, before, after)
        };
        let places = [
            place(1, 10, "", "a\nb\nc\n"),
            place(2, 20, "x\n", "y\n"),
            place(3, 30, "x\n", ""),
        ];
        let error = |row| BuildError {
            path: "src/a.rs".into(),
            row,
            message: String::new(),
        };
        assert_eq!(
            blamed(&[error(17)], &[HunkId(1)], &places),
            [HunkId(2)],
            "three lines above are gone"
        );
        assert!(blamed(&[error(20)], &[HunkId(1)], &places).is_empty());
        assert_eq!(blamed(&[error(30)], &[], &places), [HunkId(3)]);
    }

    #[test]
    fn a_test_from_the_same_turn_is_weaker_evidence() {
        let added = ["async fn retries_twice() {\n".to_owned()];
        let locked = ["it('keeps order', () => {".to_owned()];
        let cases: HashMap<&str, TestAuthor> = [
            ("client::tests::retries_twice", TestAuthor::SameTurn),
            ("client::tests::retries", TestAuthor::Earlier),
            ("keeps order", TestAuthor::Person),
        ]
        .into_iter()
        .collect();
        for (name, expected) in cases {
            assert_eq!(author(name, &added, &locked), expected, "{name}");
        }
        assert_eq!(TestAuthor::strongest(&[], &added, &locked), None);
    }
}
