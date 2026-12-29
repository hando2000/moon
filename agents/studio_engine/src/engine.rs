//! What the UI sees of Studio. The UI uses this module and the types of `studio_core`, and never
//! calls another module of this crate.

mod cleanup;
mod messages;
mod recovery;
mod release;
mod runs;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use agent_spi::Harness;
use anyhow::{Result, anyhow};
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Task};
use studio_core::{
    board::Board,
    config::{Overrides, Setup},
    model::*,
    recording::RecordingFile,
    run_log::LogLine,
    store::{Layout, Store},
};

use crate::{NOT_BUILT, git::DiffFile};

/// Everything a person can do. There is no other way in.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// `thread` is set when it was typed in that thread's pane. `beside` is what the person was
    /// looking at (`FR-CHAT-02`).
    SendMessage {
        project: ProjectId,
        thread: Option<ThreadId>,
        beside: Option<ThreadId>,
        text: String,
        attachments: Vec<PathBuf>,
    },
    TryMessageAgain(MessageId),
    AnswerCard {
        card: CardId,
        answer: CardAnswer,
    },
    Start(ThreadId),
    Pause(ThreadId),
    PauseAll(ProjectId),
    Resume(ThreadId),
    ResumeAll(ProjectId),
    KeepForLater(ThreadId),
    Delete(ThreadId),
    UndoDelete(ThreadId),
    SetProjectSetup {
        project: ProjectId,
        setup: ProjectSetup,
    },
    SaveFile {
        thread: ThreadId,
        file: ArtifactFile,
        content: String,
    },
    /// `None` goes back to the default.
    SetField {
        field: String,
        value: Option<serde_json::Value>,
    },
    UndoSetupChange(i64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StudioEvent {
    CardOpened(CardId),
    CardClosed(CardId),
    ThreadFinished(ThreadId),
    /// One sentence for a toast.
    Said(String),
}

/// What the engine needs from the rest of Moon. `plugin_studio` fills it in, tests give fakes.
/// The functions are called again for every use, so a changed setting or a new CLI counts at once.
pub struct Outside {
    /// Every harness of `AGENT_REGISTRY_SERVICE`.
    pub harnesses: Rc<dyn Fn(&App) -> Vec<Arc<dyn Harness>>>,
    /// Runs as `--studio-tools` and `--studio-reaper`: `std::env::current_exe()` in Moon.
    pub executable: PathBuf,
    /// The git binary that ships with Moon.
    pub git: PathBuf,
    /// Where a linked worktree called `name` of this repository goes (ADR-25).
    pub worktree_for: Rc<dyn Fn(&Path, &str, &App) -> Result<PathBuf>>,
    /// Files of this checkout with unsaved text or with Orbit changes nobody reviewed
    /// (`FR-MRG-03.AC5`).
    pub unsaved: Rc<dyn Fn(&Path, &App) -> Vec<PathBuf>>,
    /// `agent_chat.max_concurrent_sessions` (ADR-26).
    pub agent_limit: Rc<dyn Fn(&App) -> usize>,
    /// `agent_sandbox::Surroundings::unreadable` (ADR-24).
    pub unreadable_paths: Vec<PathBuf>,
}

pub struct StudioEngine {
    board: Board,
    setup: Setup,
    overrides: Overrides,
}

impl EventEmitter<StudioEvent> for StudioEngine {}

impl StudioEngine {
    /// Fails when the database cannot be opened. Studio then stays off and says why.
    pub fn start(
        store: Arc<dyn Store>,
        _layout: Layout,
        setup: Setup,
        _outside: Outside,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        let board = store.load()?;
        Ok(cx.new(|_| Self {
            board,
            setup,
            overrides: Overrides::default(),
        }))
    }

    /// For UI tests and visual cards.
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_board(board: Board, setup: Setup, cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self {
            board,
            setup,
            overrides: Overrides::default(),
        })
    }

    pub fn board(&self) -> &Board {
        &self.board
    }
    /// Defaults with the person's changes applied.
    pub fn setup(&self) -> &Setup {
        &self.setup
    }
    pub fn overrides(&self) -> &Overrides {
        &self.overrides
    }

    pub fn send(&mut self, _command: Command, cx: &mut Context<Self>) {
        cx.emit(StudioEvent::Said(NOT_BUILT.into()));
    }

    /// Finds or creates the project of a folder.
    pub fn open_project(
        &mut self,
        _folder: PathBuf,
        _trusted: bool,
        _cx: &mut Context<Self>,
    ) -> Task<Result<ProjectId>> {
        Task::ready(Err(anyhow!(NOT_BUILT)))
    }

    /// The last thing a running agent did.
    pub fn doing(&self, _run: AgentRunId) -> Option<&str> {
        None
    }

    // Reads that are too large for the board.
    /// The short log is the `Did` lines; the rest is for "Show full log".
    pub fn log(&self, _run: AgentRunId, _cx: &App) -> Task<Result<Vec<LogLine>>> {
        Task::ready(Err(anyhow!(NOT_BUILT)))
    }
    pub fn finished_thread(&self, _thread: ThreadId, _cx: &App) -> Task<Result<Board>> {
        Task::ready(Err(anyhow!(NOT_BUILT)))
    }
    pub fn older_messages(
        &self,
        _project: ProjectId,
        _before: MessageId,
        _cx: &App,
    ) -> Task<Result<Vec<Message>>> {
        Task::ready(Err(anyhow!(NOT_BUILT)))
    }
    pub fn files(&self, _thread: ThreadId, _cx: &App) -> Task<Result<Vec<ArtifactVersion>>> {
        Task::ready(Err(anyhow!(NOT_BUILT)))
    }
    pub fn changed_files(&self, _thread: ThreadId, _cx: &App) -> Task<Result<Vec<DiffFile>>> {
        Task::ready(Err(anyhow!(NOT_BUILT)))
    }
    /// Old and new text of one file, `None` where the file does not exist or is binary.
    pub fn file_sides(
        &self,
        _thread: ThreadId,
        _path: PathBuf,
        _cx: &App,
    ) -> Task<Result<(Option<String>, Option<String>)>> {
        Task::ready(Err(anyhow!(NOT_BUILT)))
    }
    /// The description and the directory that holds `frames.bin`.
    pub fn recording(
        &self,
        _recording: RecordingId,
        _cx: &App,
    ) -> Task<Result<(RecordingFile, PathBuf)>> {
        Task::ready(Err(anyhow!(NOT_BUILT)))
    }
}
