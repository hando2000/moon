use std::{path::PathBuf, rc::Rc};

use anyhow::Result;
use gpui::{App, Entity, SharedString, Task};
use moon_kernel::ForegroundServiceKey;

use crate::{NoteId, SessionKey, TurnSummary};

/// A run of a command that checks the code, such as `cargo check`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckRun {
    pub command: SharedString,
    pub passed: bool,
    /// The first error code of a failed run, such as `E0382`.
    pub error_code: Option<SharedString>,
}

/// What a turn's conversation says about its changes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TurnAccount {
    /// The agent's own closing words.
    pub why: Option<SharedString>,
    /// Oldest first.
    pub checks: Vec<CheckRun>,
}

/// Why the person rejected a change, in their own words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RejectReason {
    pub note: NoteId,
    pub path: String,
    pub symbol: String,
    pub reason: String,
}

/// What the review needs from the chats that made the changes. The chat plugin provides it, so
/// the review works without it too.
pub trait SessionConversationsBackend: 'static {
    /// The chat with this `id`, or without one the latest chat that works in one of `roots`.
    fn find_session(&self, id: Option<&str>, roots: &[PathBuf], cx: &App) -> Option<SessionKey>;
    /// What `turn` said, up to the first of the `later` turns. `None` when the turn is not in the
    /// chat any more.
    fn turn_account(
        &self,
        session: &SessionKey,
        turn: &TurnSummary,
        later: &[TurnSummary],
        cx: &mut App,
    ) -> Task<Option<TurnAccount>>;
    /// Why the agent cannot forget `turn` and every later turn, or `None` when it can.
    fn rewind_unavailable(
        &self,
        session: &SessionKey,
        turn: &TurnSummary,
        cx: &mut App,
    ) -> Task<Option<SharedString>>;
    /// Make the agent forget `turn` and every later turn.
    fn rewind(&self, session: &SessionKey, turn: &TurnSummary, cx: &mut App) -> Task<Result<()>>;
    /// Take the last rewind back. Fails once the conversation went on after it.
    fn undo_rewind(&self, session: &SessionKey, cx: &mut App) -> Task<Result<()>>;
    /// Give the agent a reason with the next message the person sends it.
    fn tell_reject_reason(
        &self,
        session: &SessionKey,
        reason: RejectReason,
        cx: &mut App,
    ) -> Task<Result<()>>;
    /// Withdraw a reason the agent was not given yet.
    fn withdraw_reject_reason(&self, session: &SessionKey, note: NoteId, cx: &mut App);
}

pub struct SessionConversations(pub Rc<dyn SessionConversationsBackend>);

pub const SESSION_CONVERSATIONS: ForegroundServiceKey<SessionConversations> =
    ForegroundServiceKey::new("moon.agent.session_conversations");

pub fn session_conversations(cx: &App) -> Option<Rc<dyn SessionConversationsBackend>> {
    let service: Entity<SessionConversations> =
        moon_kernel::PluginRegistry::try_global(cx)?.try_foreground(&SESSION_CONVERSATIONS)?;
    Some(service.read(cx).0.clone())
}
