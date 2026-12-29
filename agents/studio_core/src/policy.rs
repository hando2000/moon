//! The policy `PP-01` to `PP-11` (ADR-24). Pure: facts in, verdict out.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicyLine {
    Pp01,
    Pp02,
    Pp03,
    Pp04,
    Pp05,
    Pp06,
    Pp07,
    Pp08,
    Pp09,
    Pp10,
    Pp11,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow(PolicyLine),
    Ask(PolicyLine),
    Deny(PolicyLine, String),
}

/// What the engine knows about where this agent run may work.
#[derive(Clone, Debug)]
pub struct Territory {
    /// The thread's worktree, canonicalized.
    pub worktree: PathBuf,
    /// The run's directory for drafts and evidence; writable, and outside the repository
    /// (`PP-11`).
    pub scratch: PathBuf,
    /// The CLI is known to keep commands inside the worktree and to cut off their network
    /// (`RunProfileSupport::confines_commands`).
    pub commands_are_confined: bool,
    pub may_write: bool,
    pub may_search_web: bool,
}

/// A request, translated by the gate from `agent_spi::PermissionKind`. The gate does the part that
/// touches the disk (real paths, classifying commands); the policy never does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Read {
        path: PathBuf,
        secret: bool,
    },
    Write {
        path: PathBuf,
    },
    /// `forbidden` marks the commands of `PP-10`: push, changing the base branch, publishing,
    /// sending mail, deleting outside the worktree. `wants_out` marks a command that asks to run
    /// outside the sandbox or to use the network.
    Command {
        command: String,
        forbidden: bool,
        wants_out: bool,
    },
    Network {
        host: String,
    },
    WebSearch,
    /// A tool of Moon's tool server, which checks each tool's permission itself.
    MoonTool {
        tool: String,
    },
    /// Another MCP tool, or something the gate does not recognize.
    Unknown {
        title: String,
    },
}

/// The order of the arms is the order of the checks.
pub fn decide(action: &Action, territory: &Territory) -> Verdict {
    use PolicyLine::*;
    let inside = |path: &Path| path.starts_with(&territory.worktree);
    let in_scratch = |path: &Path| path.starts_with(&territory.scratch);
    match action {
        Action::Read { secret: true, .. } => {
            Verdict::Deny(Pp02, "Moon does not let Studio agents read secrets.".into())
        }
        Action::Read { path, .. } if inside(path) || in_scratch(path) => Verdict::Allow(Pp01),
        Action::Read { .. } => Verdict::Ask(Pp02),
        Action::Write { path } if in_scratch(path) => Verdict::Allow(Pp11),
        Action::Write { .. } if !territory.may_write => Verdict::Deny(
            Pp03,
            "This agent only reads. Report what you found instead.".into(),
        ),
        // An agent never writes to `.git`: Moon makes the commits.
        Action::Write { path } if inside(path) && has_component(path, ".git") => {
            Verdict::Deny(Pp10, "Moon makes the commits. Leave .git alone.".into())
        }
        // Covers `PP-03`, `PP-04` and `PP-05`: a sensitive file is written in the worktree and
        // audited before Moon commits (`audit`). ADR-24 explains why the question does not come at
        // the time of writing.
        Action::Write { path } if inside(path) => Verdict::Allow(Pp03),
        Action::Write { .. } => {
            Verdict::Deny(Pp10, "Write only inside the thread's folder.".into())
        }
        Action::Command {
            forbidden: true, ..
        } => Verdict::Deny(
            Pp10,
            "Studio agents do not push, publish or change the main branch. The person does that."
                .into(),
        ),
        Action::Command {
            wants_out: false, ..
        } if territory.commands_are_confined => Verdict::Allow(Pp07),
        Action::Command { .. } => Verdict::Ask(Pp08),
        Action::Network { .. } | Action::WebSearch if territory.may_search_web => {
            Verdict::Allow(Pp09)
        }
        Action::Network { .. } | Action::WebSearch => Verdict::Ask(Pp08),
        Action::MoonTool { .. } => Verdict::Allow(Pp06),
        Action::Unknown { .. } => Verdict::Ask(Pp08),
    }
}

/// Ignores case: on a default APFS volume `.GIT` and `.git` are the same file.
fn has_component(path: &Path, name: &str) -> bool {
    path.components()
        .any(|component| component.as_os_str().eq_ignore_ascii_case(name))
}

/// Kind of a file in an agent run's diff, for `audit` and for the lines on the Ready card. The
/// engine takes most of it from `agent_sandbox::protected_paths::classify_path`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangedFileKind {
    Ordinary,
    /// `package.json`, `Cargo.toml`, `pyproject.toml`, `go.mod` and the like when only their
    /// libraries change, and every lockfile (`PP-04`).
    Dependencies,
    /// CI, hooks, build scripts, and the `scripts` part of `package.json` (`PP-05`).
    RunsSomewhere,
    /// `.claude`, `.codex`, `.agents`, `CLAUDE.md`, `AGENTS.md`, `.moon`, `.mcp.json` (`PP-05`).
    AgentSettings,
    /// Tests that the base already has (`FR-SES-05.AC5`). Does not block; the Ready card mentions
    /// them.
    ExistingTest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: PathBuf,
    pub kind: ChangedFileKind,
}

/// Audits an agent run's diff before Moon commits. A file of kind `RunsSomewhere` or
/// `AgentSettings` that is not in `approved` needs an answer; the whole run opens a single card.
pub fn audit<'a>(changed: &'a [ChangedFile], approved: &[PathBuf]) -> Vec<&'a ChangedFile> {
    changed
        .iter()
        .filter(|file| {
            matches!(
                file.kind,
                ChangedFileKind::RunsSomewhere | ChangedFileKind::AgentSettings
            ) && !approved.contains(&file.path)
        })
        .collect()
}

/// Result of the project's test command on the exact commit to be merged. Unknown means `NotRun`,
/// and `NotRun` blocks: missing information never opens the gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestsOnCommit {
    /// The project has no test command. Does not block; it becomes a warning on the Ready card.
    NoCommand,
    NotRun,
    Failed,
    Passed,
}

/// `SBR-14`. The engine collects the facts and `merge_gate` judges them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateFacts {
    pub branch_contains_base: bool,
    pub tests: TestsOnCommit,
    pub requirements_open: Vec<i64>,
    pub person_left_test_out: bool,
    pub agents_running: usize,
    /// The repository is in the middle of a merge, rebase or cherry-pick (`FR-SETUP-02.AC3`).
    pub repository_busy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateBlock {
    BaseMoved,
    TestsNotRun,
    TestsFailed,
    RequirementsOpen,
    AgentsRunning,
    RepositoryBusy,
}

pub fn merge_gate(facts: &GateFacts) -> Vec<GateBlock> {
    let mut blocks = Vec::new();
    if !facts.branch_contains_base {
        blocks.push(GateBlock::BaseMoved);
    }
    match facts.tests {
        TestsOnCommit::NotRun => blocks.push(GateBlock::TestsNotRun),
        TestsOnCommit::Failed => blocks.push(GateBlock::TestsFailed),
        TestsOnCommit::NoCommand | TestsOnCommit::Passed => {}
    }
    if !facts.requirements_open.is_empty() && !facts.person_left_test_out {
        blocks.push(GateBlock::RequirementsOpen);
    }
    if facts.agents_running > 0 {
        blocks.push(GateBlock::AgentsRunning);
    }
    if facts.repository_busy {
        blocks.push(GateBlock::RepositoryBusy);
    }
    blocks
}
