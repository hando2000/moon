use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use agent_sandbox::{SandboxLimits, SandboxPolicy};
use agent_spi::{CancellationToken, SandboxCommand, SandboxOutput, SandboxProvider as _};
use anyhow::{Context as _, Result, bail, ensure};
use futures::FutureExt as _;
use plugin_agent_native_dsh::LocalHostSandbox;

use crate::{API_KEY_VARIABLE, CheckFileMode, Task};

const OUTPUT_BYTES: usize = 1024 * 1024;
/// Shows that a folder is a checkout, whose files may be deleted.
const MARKER: &str = "target/.agent-eval-workspace";
const TAIL_BYTES: usize = 4000;

/// A copy of the source repository that holds one commit at a time.
///
/// Only files that differ are rewritten when the commit changes, and `target/` stays, so that
/// Cargo rebuilds what changed. The copy's Git history is that one commit, because the later
/// commits contain the answers.
pub struct Checkout {
    source: PathBuf,
    root: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confinement {
    Sandbox,
    /// Runs commands with all of this account's access, which is only right for code whose author
    /// is trusted.
    Host,
}

impl Confinement {
    /// The sandbox where this machine has one that also blocks the network.
    pub async fn detect() -> Self {
        if smol::unblock(|| agent_sandbox::capabilities().contains_commands()).await {
            Self::Sandbox
        } else {
            Self::Host
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckOutcome {
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub output_tail: String,
}

impl Checkout {
    pub async fn new(source: &Path, root: &Path) -> Result<Self> {
        let source = source
            .canonicalize()
            .with_context(|| format!("opening the repository {}", source.display()))?;
        smol::fs::create_dir_all(root).await?;
        let root = root.canonicalize()?;
        ensure!(
            !root.starts_with(&source) && !source.starts_with(&root),
            "the workspace {} must be outside the repository it copies",
            root.display()
        );
        // `reset` deletes files here.
        let marker = root.join(MARKER);
        let is_empty = std::fs::read_dir(&root)?.next().is_none();
        ensure!(
            is_empty || marker.exists(),
            "{} has files that agent_eval did not create; choose an empty folder",
            root.display()
        );
        smol::fs::create_dir_all(root.join("target")).await?;
        smol::fs::write(marker, "").await?;
        Ok(Self { source, root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    async fn git(&self, arguments: &[&str]) -> Result<std::process::Output> {
        Ok(util::command::new_command("git")
            .args(arguments)
            .current_dir(&self.root)
            // The person's own settings, such as hooks or line endings, must not change a task.
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .await?)
    }

    async fn run_git(&self, arguments: &[&str]) -> Result<String> {
        let output = self.git(arguments).await?;
        ensure!(
            output.status.success(),
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Makes the files exactly those of `commit`, except for `target/`.
    pub async fn reset(&self, commit: &str) -> Result<()> {
        let git_directory = self.root.join(".git");
        if git_directory.exists() {
            smol::fs::remove_dir_all(&git_directory).await?;
        }
        self.run_git(&["init", "--quiet"]).await?;
        let source = self
            .source
            .to_str()
            .context("the repository's path must be UTF-8")?;
        self.run_git(&["fetch", "--quiet", "--no-tags", "--depth=1", source, commit])
            .await
            .with_context(|| format!("the repository does not have commit {commit}"))?;
        self.run_git(&["read-tree", commit]).await?;
        self.run_git(&["update-ref", "HEAD", commit]).await?;
        self.run_git(&["clean", "-ffdxq", "-e", "/target"]).await?;
        // Compares contents, so that equal files keep their time and Cargo does not rebuild them.
        // It fails when files differ, which is what the next command repairs.
        self.git(&["update-index", "-q", "--refresh"]).await?;
        self.run_git(&["checkout-index", "--all", "--force", "--quiet"])
            .await?;
        self.git(&["update-index", "-q", "--refresh"]).await?;
        let changes = self
            .run_git(&["status", "--porcelain", "--", ".", ":(exclude)target"])
            .await?;
        ensure!(
            changes.is_empty(),
            "the checkout differs from {commit}: {}",
            changes.trim()
        );
        // It names the repository that has the answers.
        smol::fs::remove_file(git_directory.join("FETCH_HEAD")).await?;
        Ok(())
    }

    /// Builds what the task's check needs. The checkout must hold a commit nobody has edited,
    /// because this runs outside the sandbox: it may have to download dependencies.
    pub async fn warm(&self, task: &Task, timeout: Duration) -> Result<()> {
        let Some(command) = &task.warm else {
            return Ok(());
        };
        let output = self.execute(command, Confinement::Host, timeout).await?;
        ensure!(
            output.exit_code == Some(0),
            "preparing the build for {} failed: {}",
            task.id,
            tail(&output)
        );
        Ok(())
    }

    /// Adds the task's hidden files and runs its check.
    pub async fn check(
        &self,
        task: &Task,
        confinement: Confinement,
        timeout: Duration,
    ) -> Result<CheckOutcome> {
        for file in &task.check_files {
            let path = self.root.join(&file.target);
            // The agent may have put a link there, and this runs outside the sandbox.
            if let Some(parent) = path.parent() {
                smol::fs::create_dir_all(parent).await?;
                ensure!(
                    parent.canonicalize()?.starts_with(&self.root),
                    "{} is outside the checkout",
                    file.target.display()
                );
            }
            let is_link = std::fs::symlink_metadata(&path)
                .is_ok_and(|metadata| metadata.file_type().is_symlink());
            ensure!(!is_link, "{} is a link", file.target.display());
            let content = match file.mode {
                CheckFileMode::Write => file.content.clone(),
                CheckFileMode::Append => match smol::fs::read_to_string(&path).await {
                    Ok(existing) => format!("{existing}\n{}", file.content),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(CheckOutcome {
                            passed: false,
                            exit_code: None,
                            output_tail: format!("{} does not exist", file.target.display()),
                        });
                    }
                    Err(error) => return Err(error.into()),
                },
            };
            smol::fs::write(&path, content).await?;
        }
        let output = self.execute(&task.check, confinement, timeout).await?;
        let text = text(&output);
        Ok(CheckOutcome {
            passed: output.exit_code == Some(0) && !ran_no_tests(&text),
            exit_code: output.exit_code,
            output_tail: tail(&output),
        })
    }

    async fn execute(
        &self,
        command: &str,
        confinement: Confinement,
        timeout: Duration,
    ) -> Result<SandboxOutput> {
        let shell = |program: &str, arguments: Vec<String>| SandboxCommand {
            program: program.into(),
            arguments,
            working_directory: PathBuf::new(),
        };
        let cancellation = CancellationToken::new();
        if confinement == Confinement::Sandbox {
            let root = self.root.clone();
            let policy = smol::unblock(move || SandboxPolicy::for_project(&root)).await?;
            return agent_sandbox::run(
                SandboxCommand {
                    working_directory: self.root.clone(),
                    ..shell("sh", vec!["-c".into(), command.into()])
                },
                &policy,
                &cancellation,
                SandboxLimits {
                    timeout,
                    output_bytes: OUTPUT_BYTES,
                },
            )
            .await;
        }
        let host = LocalHostSandbox.open(&self.root, &cancellation).await?;
        let target = self.root.join("target");
        let run = host
            .execute(
                shell(
                    "env",
                    vec![
                        "-u".into(),
                        API_KEY_VARIABLE.into(),
                        format!("CARGO_TARGET_DIR={}", target.display()),
                        "sh".into(),
                        "-c".into(),
                        command.into(),
                    ],
                ),
                &cancellation,
            )
            .fuse();
        // This also runs without GPUI's executor, so there is no other timer to ask.
        #[allow(clippy::disallowed_methods)]
        let expired = smol::Timer::after(timeout).fuse();
        futures::pin_mut!(run, expired);
        futures::select_biased! {
            output = run => output,
            _ = expired => Ok(SandboxOutput {
                exit_code: None,
                stdout: Vec::new(),
                stderr: format!("stopped after {} seconds", timeout.as_secs()).into_bytes(),
            }),
        }
    }

    /// Makes room for the next task, by dropping the build cache if that is what it takes.
    pub async fn ensure_free_space(&self, minimum_gigabytes: u64) -> Result<()> {
        if self.free_gigabytes().await? >= minimum_gigabytes {
            return Ok(());
        }
        let target = self.root.join("target");
        log::warn!("low disk space: deleting {}", target.display());
        smol::fs::remove_dir_all(&target).await?;
        smol::fs::create_dir_all(&target).await?;
        smol::fs::write(self.root.join(MARKER), "").await?;
        let free = self.free_gigabytes().await?;
        if free < minimum_gigabytes {
            bail!(
                "only {free} GB of disk space is free, and {minimum_gigabytes} GB must stay free"
            );
        }
        Ok(())
    }

    async fn free_gigabytes(&self) -> Result<u64> {
        let output = util::command::new_command("df")
            .arg("-Pk")
            .arg(&self.root)
            .output()
            .await?;
        ensure!(output.status.success(), "df failed");
        parse_free_gigabytes(&String::from_utf8_lossy(&output.stdout))
            .context("df printed something unexpected")
    }
}

fn parse_free_gigabytes(output: &str) -> Option<u64> {
    let kilobytes: u64 = output
        .lines()
        .nth(1)?
        .split_whitespace()
        .nth(3)?
        .parse()
        .ok()?;
    Some(kilobytes / (1024 * 1024))
}

fn text(output: &SandboxOutput) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    text
}

fn tail(output: &SandboxOutput) -> String {
    let text = text(output);
    let text = text.trim_end();
    let mut start = text.len().saturating_sub(TAIL_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text.get(start..).unwrap_or_default().to_string()
}

/// `cargo test` succeeds when its filter matches nothing, so removing the test would pass.
fn ran_no_tests(output: &str) -> bool {
    let mut counts = output.lines().filter_map(|line| {
        let count = line.strip_prefix("running ")?;
        let count = count
            .strip_suffix(" tests")
            .or_else(|| count.strip_suffix(" test"))?;
        count.parse::<u64>().ok()
    });
    let first = counts.next();
    first.is_some_and(|first| first == 0 && counts.all(|count| count == 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_that_matches_nothing_is_not_a_pass() {
        assert!(ran_no_tests("running 0 tests\n\nrunning 0 tests\n"));
        assert!(!ran_no_tests("running 0 tests\nrunning 1 test\n"));
        assert!(!ran_no_tests("a script that runs no Rust tests"));
    }

    #[test]
    fn free_space_is_read_from_df() {
        let output = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vda 263000000 1 33554432 54% /\n";
        assert_eq!(parse_free_gigabytes(output), Some(32));
        assert_eq!(parse_free_gigabytes("nonsense"), None);
    }
}
