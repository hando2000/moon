//! What an agent run is told (`SBR-13`, `FR-SES-01`). Pure: no disk.

use std::path::PathBuf;

use studio_core::{
    config::{AgentWork, ResolvedAgent, SessionSetup},
    model::{
        ArtifactFile, ArtifactVersionId, CommandResult, Requirement, StudioKind, TaskAssignment,
        ThreadWords,
    },
    outcome::{Outcome, Problem},
};

/// Everything a run may know. A field that is not here cannot leak into a session.
#[derive(Clone, Debug)]
pub struct WorkerInput<'a> {
    pub session: &'a SessionSetup,
    pub agent: &'a ResolvedAgent,
    pub work: AgentWork,
    pub instruction: &'a str,
    pub words: &'a [ThreadWords],
    /// Question and answer, oldest first.
    pub answers: &'a [(String, String)],
    pub handed_over: &'a [HandedOver],
    pub earlier_runs: &'a [EarlierRun],
    pub problems: &'a [Problem],
    pub failed_command: Option<&'a CommandResult>,
    pub task: Option<&'a TaskAssignment>,
    pub requirements: &'a [Requirement],
    pub repository_rules: &'a [(PathBuf, String)],
    pub scratch: &'a PathBuf,
    /// An earlier attempt left changes in the folder (ADR-33).
    pub continues: bool,
}

#[derive(Clone, Debug)]
pub struct HandedOver {
    pub id: ArtifactVersionId,
    pub file: ArtifactFile,
    pub content: String,
    /// Where Moon put a copy the agent can read.
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct EarlierRun {
    pub agent: String,
    pub studio: StudioKind,
    pub outcome: Outcome,
    pub files: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assembled {
    pub instructions: String,
    pub prompt: String,
    /// Written as the first line of the run log; the test of `FR-SES-01.AC1` reads it.
    pub parts: Vec<String>,
    pub reads: Vec<ArtifactVersionId>,
}

pub fn assemble(_input: &WorkerInput<'_>) -> Assembled {
    Assembled {
        instructions: String::new(),
        prompt: String::new(),
        parts: Vec::new(),
        reads: Vec::new(),
    }
}
