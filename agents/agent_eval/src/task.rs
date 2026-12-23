use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const VALIDATION_FILE: &str = "validation.json";

/// One change from the repository's history, asked for in words.
#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
    pub base_commit: String,
    pub fix_commit: String,
    pub prompt: String,
    /// A shell command that fails at the base commit and passes at the fix.
    pub check: String,
    /// Builds what `check` needs before the agent starts, so that build time counts for no branch.
    pub warm: Option<String>,
    pub check_files: Vec<CheckFile>,
}

/// A file only `check` sees. It is written after the agent has finished.
#[derive(Clone, Debug)]
pub struct CheckFile {
    pub target: PathBuf,
    pub mode: CheckFileMode,
    pub content: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckFileMode {
    /// Adds a test module to a file the agent may have changed, which reaches private items.
    Append,
    Write,
}

/// Proof that a task's check tells the base from the fix. It counts only while the task it was
/// made for is unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Validation {
    pub check_digest: String,
    pub base_passed: bool,
    pub fix_passed: bool,
    pub sandboxed: bool,
    pub platform: String,
    pub checked_at: String,
    /// The end of the check's output at the base, to tell a missing feature from a broken setup.
    pub base_output: String,
}

#[derive(Clone, Debug, Default)]
pub struct TaskSet {
    directory: PathBuf,
    pub tasks: Vec<Task>,
    pub validations: BTreeMap<String, Validation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskFile {
    base: String,
    fix: String,
    prompt: String,
    check: String,
    warm: Option<String>,
    #[serde(default)]
    files: Vec<CheckFileEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckFileEntry {
    source: PathBuf,
    target: PathBuf,
    mode: CheckFileMode,
}

impl Task {
    fn load(id: String, directory: &Path) -> Result<Self> {
        let file: TaskFile =
            toml::from_str(&std::fs::read_to_string(directory.join("task.toml"))?)?;
        for commit in [&file.base, &file.fix] {
            ensure!(
                commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "{commit:?} is not a full commit hash"
            );
        }
        ensure!(!file.prompt.trim().is_empty(), "the prompt is empty");
        ensure!(!file.check.trim().is_empty(), "the check is empty");
        let check_files = file
            .files
            .into_iter()
            .map(|entry| {
                for path in [&entry.source, &entry.target] {
                    ensure!(
                        !path.as_os_str().is_empty()
                            && path
                                .components()
                                .all(|part| matches!(part, Component::Normal(_))),
                        "{} is not a relative path",
                        path.display()
                    );
                }
                let content = std::fs::read_to_string(directory.join(&entry.source))
                    .with_context(|| format!("reading {}", entry.source.display()))?;
                Ok(CheckFile {
                    target: entry.target,
                    mode: entry.mode,
                    content,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            id,
            base_commit: file.base,
            fix_commit: file.fix,
            prompt: file.prompt.trim().to_string(),
            check: file.check,
            warm: file.warm,
            check_files,
        })
    }

    /// Identifies what validation depends on.
    pub fn check_digest(&self) -> String {
        let mut parts = vec![
            self.base_commit.clone(),
            self.fix_commit.clone(),
            self.check.clone(),
        ];
        for file in &self.check_files {
            parts.push(file.target.to_string_lossy().into_owned());
            parts.push(format!("{:?}", file.mode));
            parts.push(file.content.clone());
        }
        digest(&parts)
    }

    /// Identifies everything a run depends on, so that results of an edited task are not mixed.
    pub fn digest(&self) -> String {
        digest(&[self.check_digest(), self.prompt.clone()])
    }
}

fn digest(parts: &[String]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

impl TaskSet {
    /// Reads every folder of `directory` that has a `task.toml`; the folder's name is the task's id.
    pub fn load(directory: &Path) -> Result<Self> {
        let mut tasks = Vec::new();
        for entry in std::fs::read_dir(directory)
            .with_context(|| format!("reading the tasks in {}", directory.display()))?
        {
            let path = entry?.path();
            if !path.join("task.toml").is_file() {
                continue;
            }
            let id = path
                .file_name()
                .and_then(|name| name.to_str())
                .context("a task's folder name must be UTF-8")?
                .to_string();
            let task =
                Task::load(id.clone(), &path).with_context(|| format!("loading task {id}"))?;
            tasks.push(task);
        }
        tasks.sort_by(|left, right| left.id.cmp(&right.id));
        let validation_path = directory.join(VALIDATION_FILE);
        let validations = if validation_path.exists() {
            serde_json::from_str(&std::fs::read_to_string(&validation_path)?)
                .with_context(|| format!("reading {}", validation_path.display()))?
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            directory: directory.to_path_buf(),
            tasks,
            validations,
        })
    }

    pub fn is_validated(&self, task: &Task) -> bool {
        self.validations.get(&task.id).is_some_and(|validation| {
            validation.check_digest == task.check_digest()
                && !validation.base_passed
                && validation.fix_passed
        })
    }

    pub fn validated(&self) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|task| self.is_validated(task))
            .collect()
    }

    /// Keeps only the tasks named in `ids`, or all of them when it is empty.
    pub fn select(&mut self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let known = self
            .tasks
            .iter()
            .map(|task| task.id.as_str())
            .collect::<BTreeSet<_>>();
        for id in ids {
            ensure!(known.contains(id.as_str()), "there is no task named {id:?}");
        }
        self.tasks.retain(|task| ids.contains(&task.id));
        Ok(())
    }

    pub fn record_validation(&mut self, id: String, validation: Validation) -> Result<()> {
        self.validations.insert(id, validation);
        let mut text = serde_json::to_string_pretty(&self.validations)?;
        text.push('\n');
        let mut file = tempfile::NamedTempFile::new_in(&self.directory)?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.persist(self.directory.join(VALIDATION_FILE))?;
        Ok(())
    }
}
