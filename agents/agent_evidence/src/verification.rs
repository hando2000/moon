use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use agent_sandbox::{SandboxLimits, SandboxPolicy};
use agent_spi::{CancellationToken, SandboxCommand, SandboxOutput};
use anyhow::{Context as _, Result};
use futures::future::BoxFuture;

use crate::{
    CheckReport, CheckStatus, LockedTest, Overlay, ProjectCopy, Unrunnable, changes_the_check,
    read_check,
};

/// Runs the approved command in a copy of the project.
pub type RunCheck =
    Arc<dyn Fn(PathBuf, String) -> BoxFuture<'static, Result<SandboxOutput>> + Send + Sync>;

const CHECK_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const OUTPUT_BYTES: usize = 1024 * 1024;

/// Confined by the operating system and without network. What it builds goes to the copy's own
/// directory, so it neither locks nor touches the person's.
pub fn sandboxed() -> RunCheck {
    Arc::new(|root, command| {
        Box::pin(async move {
            let policy = smol::unblock({
                let root = root.clone();
                move || -> Result<SandboxPolicy> {
                    let mut policy = SandboxPolicy::for_project(&root)?;
                    // Tests write next to themselves, and nothing here is the person's. Paths
                    // that matter in a project protect nothing in its copy.
                    policy.writable.push(root.canonicalize()?);
                    policy.read_only_within_writable.clear();
                    Ok(policy)
                }
            })
            .await?;
            let caches = policy
                .cargo_target
                .as_deref()
                .context("the policy has no build directory")?
                .join("caches");
            agent_sandbox::run(
                SandboxCommand {
                    // The person's own work goes first.
                    program: "nice".into(),
                    arguments: vec![
                        "-n".into(),
                        "10".into(),
                        "env".into(),
                        format!("GOCACHE={}", caches.join("go").display()),
                        format!("npm_config_cache={}", caches.join("npm").display()),
                        "CI=1".into(),
                        "sh".into(),
                        "-c".into(),
                        command,
                    ],
                    working_directory: root,
                },
                &policy,
                &CancellationToken::new(),
                SandboxLimits {
                    timeout: CHECK_TIMEOUT,
                    output_bytes: OUTPUT_BYTES,
                },
            )
            .await
        })
    })
}

/// One project's copy and the command that checks it.
#[derive(Clone)]
pub struct Runner {
    copy: ProjectCopy,
    command: String,
    run: RunCheck,
}

impl Runner {
    pub fn new(copy: ProjectCopy, command: String, run: RunCheck) -> Self {
        Self { copy, command, run }
    }

    pub fn copy(&self) -> &ProjectCopy {
        &self.copy
    }

    pub async fn sync(&self, overlay: Overlay) -> Result<()> {
        let copy = self.copy.clone();
        smol::unblock(move || copy.sync(&overlay)).await
    }

    pub async fn check(&self) -> Result<CheckReport> {
        let started = Instant::now();
        let output = (self.run)(self.copy.root().to_path_buf(), self.command.clone()).await?;
        Ok(read_check(&output, started.elapsed()))
    }

    /// Checks the copy with a few files changed, then puts them back.
    pub async fn check_with(&self, files: Overlay) -> Result<CheckReport> {
        let copy = self.copy.clone();
        let earlier = smol::unblock(move || copy.replace(&files)).await?;
        let report = self.check().await;
        let copy = self.copy.clone();
        smol::unblock(move || copy.replace(&earlier)).await?;
        report
    }
}

/// What a turn did to a test the person locked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LockState {
    AsLocked,
    /// The project's file differs from the locked copy. Moon checked with the locked copy.
    Changed,
    Deleted,
}

#[derive(Clone, Debug, Default)]
pub struct TurnToVerify {
    /// What the files the turn changed held when it began, relative to the project.
    pub start: Overlay,
    /// Files that other agents are in the middle of changing, as they would be without that.
    pub others: Overlay,
    pub locked: Vec<LockedTest>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TurnOutcome {
    Passed,
    /// Failed now, and not on the code from before the turn. Empty when the build itself broke.
    Broke {
        tests: Vec<String>,
    },
    /// Everything that fails now also failed before the turn.
    AlreadyBroken,
    CouldNotRun(Unrunnable),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnVerdict {
    pub command: String,
    pub outcome: TurnOutcome,
    /// Failed before the turn too.
    pub already_failing: Vec<String>,
    /// Failed once and passed when run again on the same code.
    pub flaky: Vec<String>,
    /// The run the outcome is about.
    pub report: CheckReport,
    /// Everything Moon ran, including the code from before the turn.
    pub duration: Duration,
    /// How many files of other agents' unfinished work were left out.
    pub left_out: usize,
    /// Files of the turn that decide what the command checks.
    pub changed_check: Vec<PathBuf>,
    pub locks: Vec<(PathBuf, LockState)>,
}

impl TurnVerdict {
    /// What to tell the agent, in the words of the tools it uses.
    pub fn feedback(&self) -> Option<String> {
        let TurnOutcome::Broke { tests } = &self.outcome else {
            return None;
        };
        let mut message = format!(
            "Moon ran `{}` on your last turn in a clean copy of the project. It fails now and \
             did not fail before your turn.",
            self.command
        );
        if !tests.is_empty() {
            message.push_str("\n\nNewly failing tests:\n");
            for test in tests {
                message.push_str(&format!("- {test}\n"));
            }
        }
        for (path, state) in &self.locks {
            if *state != LockState::AsLocked {
                message.push_str(&format!(
                    "\n{} is locked by the person. Their version was used, not the one in the \
                     project. Do not change it; fix the code instead, or say why the test is wrong.",
                    path.display()
                ));
            }
        }
        message.push_str("\n\nEnd of the output:\n```\n");
        message.push_str(&self.report.output_tail);
        message.push_str("\n```");
        Some(message)
    }
}

fn lock_states(source: &Path, locked: &[LockedTest]) -> Vec<(PathBuf, LockState)> {
    locked
        .iter()
        .map(|test| {
            let state = match std::fs::read(source.join(&test.path)) {
                Ok(content) if content == test.text.as_bytes() => LockState::AsLocked,
                Ok(_) => LockState::Changed,
                Err(_) => LockState::Deleted,
            };
            (test.path.clone(), state)
        })
        .collect()
}

/// The overlay for checking the project as it is, with the person's version of locked tests.
pub fn present(others: &Overlay, locked: &[LockedTest]) -> Overlay {
    let mut overlay = others.clone();
    for test in locked {
        overlay.insert(test.path.clone(), Some(test.text.clone()));
    }
    overlay
}

/// Checks the project after a turn. Only when that fails does it also check the code from before
/// the turn, which tells what the turn broke from what was broken already.
pub async fn verify_turn(
    runner: &Runner,
    source: &Path,
    turn: TurnToVerify,
) -> Result<TurnVerdict> {
    let started = Instant::now();
    let now = present(&turn.others, &turn.locked);
    runner.sync(now).await?;
    let mut report = runner.check().await?;
    let mut flaky = Vec::new();
    if !report.failed_tests.is_empty() {
        let first = report;
        report = runner.check().await?;
        flaky = first
            .failed_tests
            .into_iter()
            .filter(|test| !report.failed_tests.contains(test))
            .collect();
    }
    let mut already_failing = Vec::new();
    let outcome = match &report.status {
        CheckStatus::Passed => TurnOutcome::Passed,
        CheckStatus::CouldNotRun(reason) => TurnOutcome::CouldNotRun(reason.clone()),
        CheckStatus::Failed => {
            let mut before = turn.others.clone();
            before.extend(turn.start.clone());
            // The turn's own files go back, but a locked test judges the old code as well.
            runner.sync(present(&before, &turn.locked)).await?;
            let earlier = runner.check().await?;
            if report.build_is_broken() {
                if earlier.build_is_broken() {
                    TurnOutcome::AlreadyBroken
                } else {
                    TurnOutcome::Broke { tests: Vec::new() }
                }
            } else {
                let (known, new): (Vec<_>, Vec<_>) = report
                    .failed_tests
                    .iter()
                    .cloned()
                    .partition(|test| earlier.failed_tests.contains(test));
                already_failing = known;
                if new.is_empty() {
                    TurnOutcome::AlreadyBroken
                } else {
                    TurnOutcome::Broke { tests: new }
                }
            }
        }
    };
    let locks = smol::unblock({
        let source = source.to_path_buf();
        let locked = turn.locked;
        move || lock_states(&source, &locked)
    })
    .await;
    Ok(TurnVerdict {
        command: runner.command.clone(),
        outcome,
        already_failing,
        flaky,
        report,
        duration: started.elapsed(),
        left_out: turn.others.len(),
        changed_check: turn
            .start
            .into_keys()
            .filter(|path| changes_the_check(path))
            .collect(),
        locks,
    })
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use std::{fs, sync::atomic::AtomicUsize, sync::atomic::Ordering};

    use super::*;

    /// A "test suite" in which every line of `tests.txt` names a word that `code.txt` must have.
    /// `broken` in the code stands for a build that fails.
    pub(crate) const SUITE: &str = r#"
        if grep -q broken code.txt; then
            echo "error: broken" >&2
            echo " --> code.txt:$(grep -n broken code.txt | head -1 | cut -d: -f1):1" >&2
            exit 101
        fi
        failed=0; passed=0
        while read -r word; do
            if grep -q "$word" code.txt; then passed=$((passed + 1)); else
                echo "test $word ... FAILED"; failed=1; fi
        done < tests.txt
        echo "test result: $passed passed"
        exit $failed
    "#;

    pub(crate) fn unconfined() -> RunCheck {
        Arc::new(|root, command| {
            Box::pin(async move {
                let output = smol::process::Command::new("sh")
                    .args(["-c", &command])
                    .current_dir(root)
                    .output()
                    .await?;
                Ok(SandboxOutput {
                    exit_code: output.status.code(),
                    stdout: output.stdout,
                    stderr: output.stderr,
                })
            })
        })
    }

    pub(crate) fn project(
        code: &str,
        tests: &str,
        command: &str,
        run: RunCheck,
    ) -> (tempfile::TempDir, PathBuf, Runner) {
        let directory = tempfile::tempdir().expect("directory");
        let source = directory.path().join("project");
        fs::create_dir(&source).expect("project");
        fs::write(source.join("code.txt"), code).expect("code");
        fs::write(source.join("tests.txt"), tests).expect("tests");
        let copy = ProjectCopy::open(&source, &directory.path().join("copies")).expect("copy");
        let runner = Runner::new(copy, command.into(), run);
        (directory, source, runner)
    }

    fn start(files: &[(&str, &str)]) -> Overlay {
        files
            .iter()
            .map(|(name, text)| ((*name).into(), Some((*text).into())))
            .collect()
    }

    #[test]
    fn a_turn_answers_only_for_what_it_broke() {
        smol::block_on(async {
            let (_directory, source, runner) =
                project("retry\n", "retry\nbackoff\nrename\n", SUITE, unconfined());
            let verdict = verify_turn(
                &runner,
                &source,
                TurnToVerify {
                    start: start(&[("code.txt", "backoff\n"), ("Cargo.toml", "")]),
                    ..Default::default()
                },
            )
            .await
            .expect("verdict");
            assert_eq!(
                verdict.outcome,
                TurnOutcome::Broke {
                    tests: vec!["backoff".into()]
                }
            );
            assert_eq!(verdict.already_failing, ["rename"]);
            assert_eq!(verdict.changed_check, [PathBuf::from("Cargo.toml")]);
            assert!(verdict.feedback().expect("feedback").contains("- backoff"));
            assert_eq!(
                fs::read_to_string(source.join("code.txt")).expect("code"),
                "retry\n",
                "the project itself is never touched"
            );
        });
    }

    #[test]
    fn a_build_that_was_broken_before_is_not_the_turns_doing() {
        smol::block_on(async {
            let (_directory, source, runner) = project("broken\n", "retry\n", SUITE, unconfined());
            let mut turn = TurnToVerify {
                start: start(&[("code.txt", "also broken\n")]),
                ..Default::default()
            };
            let verdict = verify_turn(&runner, &source, turn.clone())
                .await
                .expect("verdict");
            assert_eq!(verdict.outcome, TurnOutcome::AlreadyBroken);
            assert_eq!(verdict.feedback(), None);
            turn.start = start(&[("code.txt", "retry\n")]);
            let verdict = verify_turn(&runner, &source, turn).await.expect("verdict");
            assert_eq!(verdict.outcome, TurnOutcome::Broke { tests: Vec::new() });
        });
    }

    #[test]
    fn work_in_progress_elsewhere_is_left_out() {
        smol::block_on(async {
            let (_directory, source, runner) =
                project("half broken\n", "retry\n", SUITE, unconfined());
            let verdict = verify_turn(
                &runner,
                &source,
                TurnToVerify {
                    others: start(&[("code.txt", "retry\n")]),
                    ..Default::default()
                },
            )
            .await
            .expect("verdict");
            assert_eq!(verdict.outcome, TurnOutcome::Passed);
            assert_eq!(verdict.left_out, 1);
        });
    }

    #[test]
    fn a_locked_test_counts_even_when_the_agent_removes_it() {
        smol::block_on(async {
            let (_directory, source, runner) =
                project("something\n", "something\n", SUITE, unconfined());
            let locked = LockedTest {
                path: "tests.txt".into(),
                text: "retry\n".into(),
            };
            for state in [LockState::Changed, LockState::Deleted] {
                if state == LockState::Deleted {
                    fs::remove_file(source.join("tests.txt")).expect("delete");
                }
                let verdict = verify_turn(
                    &runner,
                    &source,
                    TurnToVerify {
                        start: start(&[("code.txt", "retry\n"), ("tests.txt", "retry\n")]),
                        locked: vec![locked.clone()],
                        ..Default::default()
                    },
                )
                .await
                .expect("verdict");
                assert_eq!(
                    verdict.outcome,
                    TurnOutcome::Broke {
                        tests: vec!["retry".into()]
                    }
                );
                assert_eq!(verdict.locks, [("tests.txt".into(), state)]);
                assert!(verdict.feedback().expect("feedback").contains("locked"));
            }
        });
    }

    #[test]
    fn a_failure_that_does_not_repeat_is_reported_as_flaky() {
        smol::block_on(async {
            let runs = Arc::new(AtomicUsize::new(0));
            let run: RunCheck = Arc::new(move |_, _| {
                let first = runs.fetch_add(1, Ordering::SeqCst) == 0;
                Box::pin(async move {
                    Ok(SandboxOutput {
                        exit_code: Some(i32::from(first)),
                        stdout: if first {
                            b"test timing ... FAILED".to_vec()
                        } else {
                            b"1 passed".to_vec()
                        },
                        stderr: Vec::new(),
                    })
                })
            });
            let (_directory, source, runner) = project("", "", "", run);
            let verdict = verify_turn(&runner, &source, TurnToVerify::default())
                .await
                .expect("verdict");
            assert_eq!(verdict.outcome, TurnOutcome::Passed);
            assert_eq!(verdict.flaky, ["timing"]);
        });
    }

    #[test]
    fn the_real_sandbox_lets_a_check_write_only_in_the_copy() {
        smol::block_on(async {
            if !smol::unblock(|| agent_sandbox::capabilities().contains_commands()).await {
                return;
            }
            let (directory, source, runner) = project(
                "retry\n",
                "retry\n",
                r#"echo x > made-by-test && echo x > "$CARGO_TARGET_DIR/built" || exit 1
                   if (echo x > "$(cat outside.txt)") 2>/dev/null; then exit 3; fi
                   echo "1 passed""#,
                sandboxed(),
            );
            // Outside the temporary directory, which the sandbox replaces with its own.
            let probe = source.join("tests.txt");
            fs::write(source.join("outside.txt"), probe.display().to_string()).expect("probe");
            let verdict = verify_turn(&runner, &source, TurnToVerify::default())
                .await
                .expect("verdict");
            assert_eq!(
                verdict.outcome,
                TurnOutcome::Passed,
                "{}",
                verdict.report.output_tail
            );
            assert!(runner.copy().root().join("made-by-test").exists());
            assert_eq!(
                fs::read_to_string(&probe).expect("tests"),
                "retry\n",
                "the project is read-only"
            );
            let root = runner.copy().root().canonicalize().expect("copy");
            agent_sandbox::AgentTargets::default()
                .clear(&root)
                .expect("clean up");
            drop(directory);
        });
    }
}
