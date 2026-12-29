//! The state in memory: a full copy of the rows that are still live in the database.

use std::collections::BTreeMap;

use crate::model::*;

/// The engine keeps exactly one `Board`, on the foreground. The UI reads it instead of the
/// database, except for logs and old file contents. A `Done` thread has only its `Thread` row
/// here; its sessions are loaded when the thread is opened.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Board {
    pub projects: BTreeMap<ProjectId, Project>,
    pub threads: BTreeMap<ThreadId, Thread>,
    pub sessions: BTreeMap<SessionId, Session>,
    pub step_runs: BTreeMap<StepRunId, StepRun>,
    pub agent_runs: BTreeMap<AgentRunId, AgentRun>,
    pub cards: BTreeMap<CardId, Card>,
    pub requirements: BTreeMap<RequirementId, Requirement>,
    /// The latest 200 messages of each project; older ones are read from `Store` in pages.
    pub messages: BTreeMap<MessageId, Message>,
}

/// A change to exactly one row. It overwrites the whole row: rows are small, and one transaction
/// holds them all.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Project(Project),
    Thread(Thread),
    ThreadWords(ThreadWords),
    Session(Session),
    StepRun(StepRun),
    AgentRun(AgentRun),
    Card(Card),
    ArtifactVersion(ArtifactVersion),
    Requirement(Requirement),
    Message(Message),
    Recording(Recording),
    ThreadVersion(ThreadVersion),
    /// `merge_journal` is written before git is touched and removed once the outcome is known
    /// (ADR-29).
    MergeStarted(MergeJournal),
    MergeFinished(ThreadId),
    CommandApproved {
        project: ProjectId,
        command: ProjectCommand,
        at: Millis,
    },
    /// An empty `value` goes back to the default.
    Override {
        field: String,
        value: Option<serde_json::Value>,
    },
    SetupChange(SetupChangeRow),
    /// Removes the thread and everything it owns, once Undo has expired.
    RemoveThread(ThreadId),
}
