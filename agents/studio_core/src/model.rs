//! The rows. Field names match the column names in `schema.sql`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Milliseconds since the Unix epoch, UTC. This crate never reads the clock: the caller passes
/// `now`.
pub type Millis = i64;

macro_rules! row_id {
    ($($(#[$meta:meta])* $name:ident),* $(,)?) => {$(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub i64);
    )*};
}

row_id!(
    ProjectId,
    /// The database key. The `#n` a person sees is `Thread::number` (`SBR-19`).
    ThreadId,
    SessionId,
    StepRunId,
    AgentRunId,
    CardId,
    MessageId,
    ArtifactVersionId,
    RequirementId,
    RecordingId,
);

/// The declaration order is the order of a route (`SBR-05`), so `Ord` can check a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioKind {
    Research,
    Plan,
    SolutionDesign,
    UiUxDesign,
    Build,
    Test,
    Release,
}

/// `T-TH-*`. A `Deleted` thread stays in the database until Undo expires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "name")]
pub enum ThreadState {
    Later {
        reason: LaterReason,
    },
    Waiting,
    Working,
    NeedsYou,
    Ready,
    Paused {
        reason: PauseReason,
    },
    Merging,
    Done {
        at: Millis,
    },
    /// `before` lets Undo put the thread back where it was (`T-TH-18`).
    Deleted {
        at: Millis,
        before: Box<ThreadState>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaterReason {
    SavedByRequest,
    ResearchDone,
    PutAside,
    LeftOut {
        from: ThreadId,
        requirement: RequirementId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    ByPerson,
    /// `until` is empty when the CLI gives no time: try again every 30 minutes (`FR-LIM-01.AC2`).
    Limit {
        provider: String,
        until: Option<Millis>,
    },
    Offline,
    MoonWasClosed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Waiting,
    Running,
    NeedsYou,
    Paused,
    OnHold,
    Done,
    Dropped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    NotStarted,
    Running,
    Done,
    SentBack,
    Stuck,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunState {
    /// Waiting for a free place, `SBR-11`.
    Queued,
    Running,
    /// Waiting for the person at `CARD-ALLOW`; the CLI process is still alive.
    WaitingForPermission,
    Finished,
    /// Stopped or dead. Never continued, only run again (ADR-33).
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardState {
    Open,
    Answered,
    Withdrawn,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    /// Root of the git repository (`git rev-parse --show-toplevel`), canonicalized. Unique together
    /// with `app_dir`.
    pub root: PathBuf,
    /// The subdirectory the person opened, relative to `root`; empty for the root itself
    /// (`FR-SETUP-02.AC4`).
    pub app_dir: PathBuf,
    pub next_thread_number: i64,
    pub next_requirement_number: i64,
    pub setup: ProjectSetup,
}

/// The commands here take effect only once `approved_at` is set (`FR-PERM-02`, `FR-CARD-12`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSetup {
    pub base_branch: Option<String>,
    pub install: Option<ProjectCommand>,
    pub test: Option<ProjectCommand>,
    /// `{port}` in the command is replaced by the port of the run; Moon always sets `PORT` as
    /// well.
    pub start: Option<ProjectCommand>,
    pub after_merge: Option<ProjectCommand>,
    /// Paths, relative to the repository root, of the git-ignored files that are copied into the
    /// worktree. Names only.
    pub copied_files: Vec<PathBuf>,
    pub rules: Vec<String>,
    pub approved_at: Option<Millis>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCommand {
    pub command: String,
    /// SHA-256 of every script in the repository that the command leads to, taken when it was
    /// approved. A different value asks again (`FR-PERM-02.AC3`).
    pub fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: ThreadId,
    pub project: ProjectId,
    pub number: i64,
    pub name: String,
    pub state: ThreadState,
    pub route: Vec<StudioKind>,
    pub route_reason: String,
    pub left_out: Vec<LeftOutStudio>,
    /// `moon/{NN}-{slug}`. Empty until the first session starts.
    pub branch: Option<String>,
    pub base_commit: Option<String>,
    pub worktree: Option<PathBuf>,
    pub version: i64,
    pub created_at: Millis,
    pub updated_at: Millis,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOutStudio {
    pub studio: StudioKind,
    pub reason: String,
    pub by_person: bool,
}

/// What the person said for a thread. Rows are only added, never changed or removed (`SBR-20`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadWords {
    pub thread: ThreadId,
    pub version: i64,
    pub message: MessageId,
    pub text: String,
    /// The frame that was paused when the person chose "Ask for a change" (`FR-MRG-05`).
    pub frame: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    pub thread: ThreadId,
    pub version: i64,
    pub studio: StudioKind,
    pub state: SessionState,
    /// The configuration copied at the start (`SBR-12`). Empty while the session has never run.
    pub setup: Option<crate::config::SessionSetup>,
    pub reads: Vec<ArtifactVersionId>,
    pub times_reopened: i64,
    pub summary: Option<String>,
    pub started_at: Option<Millis>,
    pub ended_at: Option<Millis>,
}

/// One run of one step. Running it again adds a row; the old row stays readable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepRun {
    pub id: StepRunId,
    pub session: SessionId,
    /// Position in `SessionSetup::steps`.
    pub step: usize,
    pub attempt: i64,
    pub state: StepState,
    /// Counted as in `SBR-08`; only meaningful for a checking step.
    pub times_sent_back: i64,
    pub problems: Vec<crate::outcome::Problem>,
    pub command: Option<CommandResult>,
    /// Commit of the thread branch right after the step. The next step's diff starts here and a
    /// lost worktree is rebuilt from it; it is not used to roll back.
    pub commit_after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandResult {
    pub command: String,
    pub commit: String,
    /// `None` when it timed out or was killed.
    pub exit_code: Option<i32>,
    /// The last 200 lines, with secrets masked (`SBR-23`).
    pub output_tail: String,
    pub duration_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentRun {
    pub id: AgentRunId,
    pub step_run: StepRunId,
    pub agent: String,
    /// Moon's `AgentProfileId`: `claude-code`, `codex` and so on.
    pub provider: String,
    pub model: String,
    pub task: Option<TaskAssignment>,
    pub state: AgentRunState,
    pub outcome: Option<crate::outcome::Outcome>,
    /// The CLI's conversation id. Only used to ask for the outcome again within the same run.
    pub native_session: Option<String>,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub started_at: Option<Millis>,
    pub ended_at: Option<Millis>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAssignment {
    pub title: String,
    pub files: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactFile {
    Research,
    Prd,
    Solution,
    Ux,
    TestReport,
    Release,
}

impl ArtifactFile {
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Research => "research.md",
            Self::Prd => "PRD.md",
            Self::Solution => "solution.md",
            Self::Ux => "ux.md",
            Self::TestReport => "test-report.md",
            Self::Release => "release.md",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtifactVersion {
    pub id: ArtifactVersionId,
    pub thread: ThreadId,
    pub thread_version: i64,
    pub file: ArtifactFile,
    pub number: i64,
    /// Name of the role, or `You`.
    pub author: String,
    pub content: String,
    pub saved_at: Millis,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Requirement {
    pub id: RequirementId,
    pub thread: ThreadId,
    pub thread_version: i64,
    /// `R<n>`, allocated per project when `PRD.md` is saved (`FR-HAND-06`).
    pub number: i64,
    pub sentence: String,
    pub check: String,
    pub result: RequirementResult,
    pub evidence: Vec<Evidence>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementResult {
    NotRun,
    Passed,
    Failed,
    CouldNotCheck,
    LeftOut,
}

/// `path` is relative to the thread's evidence directory (`store::Layout::evidence`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Evidence {
    Screenshot { path: PathBuf },
    CommandOutput { path: PathBuf },
    RecordingPart { recording: RecordingId, part: usize },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recording {
    pub id: RecordingId,
    pub thread: ThreadId,
    pub thread_version: i64,
    pub commit: String,
    pub duration_ms: i64,
    pub bytes: i64,
    pub created_at: Millis,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadVersion {
    pub thread: ThreadId,
    pub version: i64,
    pub merge_commit: Option<String>,
    pub merged_at: Option<Millis>,
    pub after_merge: Option<CommandResult>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeJournal {
    pub thread: ThreadId,
    pub base_branch: String,
    pub old_base: String,
    pub merge_commit: String,
    /// The working copy that has the base branch open, if any.
    pub checkout: Option<PathBuf>,
    pub started_at: Millis,
}

/// One configuration change made in chat (`FR-SAY-*`). `old` is empty when the field was never
/// edited.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetupChangeRow {
    pub id: i64,
    pub message: Option<MessageId>,
    pub fields: Vec<ChangedField>,
    pub undone: bool,
    pub at: Millis,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangedField {
    pub field: String,
    pub old: Option<serde_json::Value>,
    pub new: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub project: ProjectId,
    /// Set when the message was typed in a thread's pane.
    pub thread: Option<ThreadId>,
    pub from: MessageFrom,
    pub text: String,
    pub attachments: Vec<PathBuf>,
    pub at: Millis,
    pub state: MessageState,
    /// The threads and the card this message created, drawn in the chat.
    pub created_threads: Vec<ThreadId>,
    pub card: Option<CardId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageFrom {
    Person,
    MainAgent,
    Moon,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageState {
    /// Saved, and Main Agent is not done with it. Found after a restart, it is processed again.
    Pending,
    Handled,
    /// Main Agent could not run; the message has a button to try again.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: CardId,
    pub project: ProjectId,
    pub thread: Option<ThreadId>,
    pub session: Option<SessionId>,
    pub state: CardState,
    pub body: CardBody,
    pub answer: Option<CardAnswer>,
    pub opened_at: Millis,
    pub closed_at: Option<Millis>,
    /// One sentence, when `Withdrawn`.
    pub withdrawn_because: Option<String>,
}

/// The ten kinds of `FR-CARD-01`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum CardBody {
    Question {
        question: String,
        options: Vec<CardOption>,
    },
    Build {
        summary: String,
        recommended: bool,
    },
    Look {
        file: ArtifactVersionId,
    },
    Ready(ReadyCard),
    Stuck {
        step: String,
        requirement: Option<RequirementId>,
        times: i64,
        problem: String,
        stronger_model: Option<ModelChoice>,
    },
    Limit {
        provider: String,
        until: Option<Millis>,
        instead: Option<ModelChoice>,
    },
    Allow(AllowCard),
    Conflict {
        files: Vec<PathBuf>,
        other_thread: Option<ThreadId>,
    },
    Stopped {
        error: ErrorCode,
        sentence: String,
        log_tail: String,
    },
    Project {
        guess: ProjectSetup,
        missing_git: bool,
        first_commit_files: Vec<PathBuf>,
        secret_files: Vec<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardOption {
    pub label: String,
    pub consequence: String,
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    pub provider: String,
    pub model: String,
}

/// Moon computes every number here (`SBR-18`); none comes from what an agent said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadyCard {
    /// The commit of the thread branch that would be merged. The Merge button counts only for this
    /// commit.
    pub commit: String,
    pub base: String,
    pub files_changed: usize,
    pub requirements_passed: usize,
    pub requirements_total: usize,
    pub older_checks_passed: usize,
    pub recording: Option<RecordingId>,
    pub warnings: Vec<ReadyWarning>,
    /// Why the last press on Merge did not work: one sentence for the person (`FR-MRG-03.AC2`).
    pub merge_problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ReadyWarning {
    NotTested,
    NoTestCommand,
    LeftOut {
        requirements: Vec<i64>,
    },
    NoRecording {
        because: String,
    },
    RecordedBeforeUpdate,
    /// QA saw something that the words of the requirement do not decide (ADR-32). Does not block
    /// the merge.
    QaUnsure {
        /// `0` is the person's own words.
        requirement: i64,
        sentence: String,
    },
    /// Git has no name or email for the person, so the commits say "Moon". Does not block the
    /// merge.
    NoGitIdentity,
    SensitiveFiles {
        sentence: String,
        paths: Vec<PathBuf>,
    },
    TestsChanged {
        paths: Vec<PathBuf>,
    },
    AfterMergeCommand {
        command: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AllowCard {
    pub agent_run: AgentRunId,
    pub line: crate::policy::PolicyLine,
    /// The exact command, path or host the agent asked for, never the agent's explanation.
    pub what: String,
    /// `true` when the agent already did it in the worktree and the question is whether to keep it
    /// or put it back (ADR-24).
    pub after_the_fact: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum CardAnswer {
    Option {
        index: usize,
    },
    Text {
        text: String,
    },
    Merge,
    AskForChange {
        text: String,
        frame: Option<PathBuf>,
    },
    TryAgain {
        model: Option<ModelChoice>,
    },
    LeaveOut,
    Wait,
    Switch {
        to: ModelChoice,
    },
    Allow {
        always_in_project: bool,
    },
    DoNotAllow,
    UseSetup {
        setup: ProjectSetup,
    },
    StartGit,
}

/// The errors of `FR-ERR-01`. `E08` here is `E-08` there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    E01,
    E02,
    E03,
    E04,
    E05,
    E06,
    E07,
    E08,
    E09,
    E10,
    E11,
    E12,
    E13,
    E14,
    E15,
    E16,
    E17,
    E18,
    E19,
    E20,
    E21,
    E22,
    E23,
    E24,
    E25,
    /// An error of Moon itself, with no code of its own. The card shows the error's own sentence.
    Moon,
}
