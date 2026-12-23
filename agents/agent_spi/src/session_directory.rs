use std::{ops::Range, path::PathBuf, rc::Rc};

use gpui::{App, Entity, EventEmitter, SharedString, Window};
use moon_kernel::ForegroundServiceKey;

use crate::{AgentMode, AgentProfileId, SessionPhase};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionHandle(pub SharedString);

/// Context attached to a turn (AC-03.1).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContextChip {
    /// Rows are zero-based and the end is exclusive.
    Selection { path: PathBuf, rows: Range<u32> },
    File { path: PathBuf },
    Symbol { path: PathBuf, name: SharedString },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TurnOrigin {
    Orbit,
    InlineAsk,
    MoonBar,
    Home,
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TurnRequest {
    /// `None` means the default agent.
    pub provider: Option<AgentProfileId>,
    /// `None` means the session's default mode.
    pub mode: Option<AgentMode>,
    pub text: String,
    pub context: Vec<ContextChip>,
    pub origin: TurnOrigin,
    pub worktree: Option<PathBuf>,
}

impl TurnRequest {
    pub fn new(text: impl Into<String>, origin: TurnOrigin) -> Self {
        Self {
            provider: None,
            mode: None,
            text: text.into(),
            context: Vec::new(),
            origin,
            worktree: None,
        }
    }

    pub fn provider(mut self, provider: AgentProfileId) -> Self {
        self.provider = Some(provider);
        self
    }

    pub fn mode(mut self, mode: AgentMode) -> Self {
        self.mode = Some(mode);
        self
    }

    pub fn context(mut self, context: Vec<ContextChip>) -> Self {
        self.context = context;
        self
    }

    pub fn worktree(mut self, worktree: PathBuf) -> Self {
        self.worktree = Some(worktree);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StartRefused {
    /// The worktree is not trusted (BR-31, AC-10.1).
    Restricted,
    /// No provider is ready; the caller shows UC-03 E3.
    NoProviderReady,
    ConcurrencyLimit { queued: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionSummary {
    pub handle: SessionHandle,
    pub provider: AgentProfileId,
    pub title: SharedString,
    pub phase: SessionPhase,
    /// From `agent_changes::pending_count` (AC-02.2).
    pub pending_review: usize,
    pub finished_while_away: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionTarget {
    Session(SessionHandle),
    ToolRow {
        session: SessionHandle,
        tool_use_id: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum SessionDirectoryEvent {
    PhaseChanged {
        session: SessionHandle,
        phase: SessionPhase,
    },
    SessionsChanged,
}

/// The one way to start an agent turn, from Orbit, ⌘I, Moon Bar `/` and Home.
///
/// Contract (03 §2.5): D1 `start_turn` is the only trust gate: an untrusted worktree returns
/// `Restricted` and creates no session. D2 no ready provider returns `NoProviderReady`; callers
/// treat a missing directory the same way. D4 `ConcurrencyLimit` follows the settings.
pub trait AgentSessionDirectory: 'static {
    fn start_turn(
        &self,
        request: TurnRequest,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<SessionHandle, StartRefused>;
    /// The agent a request without a provider goes to, or `None` when none is ready.
    fn default_agent(&self, _cx: &App) -> Option<AgentProfileId> {
        None
    }
    fn sessions(&self, cx: &App) -> Vec<SessionSummary>;
    /// Sessions a quit would stop.
    ///
    /// The live directory counts `AgentSession::is_working`: the flag is set while
    /// the phase is still `WarmingUp` and can stay set after the phase leaves
    /// `Working`. This default only sees phase, so it counts `Working` and `WarmingUp`.
    fn working_session_count(&self, cx: &App) -> usize {
        self.sessions(cx)
            .iter()
            .filter(|session| {
                matches!(
                    session.phase,
                    SessionPhase::Working | SessionPhase::WarmingUp
                )
            })
            .count()
    }
    fn send_message(&self, session: &SessionHandle, text: String, cx: &mut App);
    fn focus(&self, target: SessionTarget, window: &mut Window, cx: &mut App);
    fn phase(&self, session: &SessionHandle, cx: &App) -> Option<SessionPhase>;
}

/// A concrete type, because [`ForegroundServiceKey`] needs `T: Sized` (03 §1.6).
pub struct SessionDirectory(pub Rc<dyn AgentSessionDirectory>);

impl EventEmitter<SessionDirectoryEvent> for SessionDirectory {}

pub const AGENT_SESSION_DIRECTORY: ForegroundServiceKey<SessionDirectory> =
    ForegroundServiceKey::new("moon.agent.session_directory");

pub fn session_directory(cx: &App) -> Option<Entity<SessionDirectory>> {
    moon_kernel::PluginRegistry::try_global(cx)
        .and_then(|kernel| kernel.try_foreground(&AGENT_SESSION_DIRECTORY))
}
