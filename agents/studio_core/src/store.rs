//! Storage (ADR-23).

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::board::{Board, Change};
use crate::model::*;

/// `PRAGMA user_version`. Goes up with each new migration. A released migration is never edited.
pub const SCHEMA_VERSION: i64 = 1;
pub const SCHEMA: &str = include_str!("schema.sql");
/// Set on every connection. `synchronous = FULL` because `SBR-16` includes power loss.
pub const CONNECTION_PRAGMAS: &str = "PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;";

/// Every path Studio uses. The data is in `<data_dir>/studio`, where `data_dir` is
/// `paths::data_dir()`; agents cannot read it. What an agent has to read, Moon copies to
/// `scratch`, in the operating system's temporary directory.
#[derive(Clone, Debug)]
pub struct Layout {
    pub root: PathBuf,
    pub temporary: PathBuf,
}

impl Layout {
    pub fn new(data_dir: &Path, temporary: &Path) -> Self {
        // Each data directory numbers its agent runs separately, so two Moons that run at the same
        // time must not share drafts. The whole path is hashed because the last names can be equal,
        // and with FNV-1a because `DefaultHasher` may change between builds.
        let mut hash: u64 = 0xcbf29ce484222325;
        for byte in data_dir.to_string_lossy().bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        Self {
            root: data_dir.join("studio"),
            temporary: temporary.join(format!("moon-studio-{hash:016x}")),
        }
    }
    pub fn database(&self) -> PathBuf {
        self.root.join("studio.sqlite")
    }
    pub fn thread(&self, project: ProjectId, number: i64) -> PathBuf {
        self.root
            .join("projects")
            .join(project.0.to_string())
            .join("threads")
            .join(number.to_string())
    }
    /// JSONL, one `run_log::LogLine` per line.
    pub fn run_log(&self, project: ProjectId, number: i64, run: AgentRunId) -> PathBuf {
        self.thread(project, number)
            .join("logs")
            .join(format!("{}.jsonl", run.0))
    }
    /// Where the agent writes drafts and where Moon puts copies of handover files and images. The
    /// script and images of a check are copied to `evidence` as soon as `run_in_app` is done.
    pub fn scratch(&self, run: AgentRunId) -> PathBuf {
        self.temporary.join(run.0.to_string())
    }
    pub fn evidence(&self, project: ProjectId, number: i64, version: i64) -> PathBuf {
        self.thread(project, number)
            .join("evidence")
            .join(version.to_string())
    }
    pub fn recording(&self, project: ProjectId, number: i64, recording: RecordingId) -> PathBuf {
        self.thread(project, number)
            .join("recordings")
            .join(recording.0.to_string())
    }
    /// The app's own data when it runs from this thread (`FR-SETUP-03.AC4`).
    pub fn app_data(&self, project: ProjectId, number: i64) -> PathBuf {
        self.thread(project, number).join("app-data")
    }
    pub fn browser_tools(&self) -> PathBuf {
        self.root.join("tools")
    }
}

/// Synchronous; runs on the background executor. The engine is the only writer.
pub trait Store: Send + Sync {
    /// Returns an error when the database cannot be opened. Never falls back to a database in
    /// memory, and never moves the file away as `db::AppDatabase` does (ADR-23).
    fn load(&self) -> Result<Board>;
    /// One transaction. Returns once it is on disk.
    fn commit(&self, changes: &[Change]) -> Result<()>;
    fn messages_before(
        &self,
        project: ProjectId,
        before: MessageId,
        limit: usize,
    ) -> Result<Vec<Message>>;
    fn finished_thread(&self, thread: ThreadId) -> Result<Board>;
    fn artifact_versions(&self, thread: ThreadId) -> Result<Vec<ArtifactVersion>>;
    /// Allocates the `R<n>` numbers and writes `PRD.md` in the same transaction
    /// (`FR-HAND-06.AC2`).
    fn save_prd(
        &self,
        version: ArtifactVersion,
        drafts: &[RequirementDraft],
    ) -> Result<(ArtifactVersion, Vec<Requirement>)>;
    fn highest_id(&self) -> Result<i64>;
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RequirementDraft {
    /// The number it already has, when the agent keeps an old requirement.
    #[serde(default)]
    pub number: Option<i64>,
    pub sentence: String,
    pub check: String,
}
