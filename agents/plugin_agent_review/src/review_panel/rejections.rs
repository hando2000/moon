use agent_changes::{
    AgentHunk, DecisionId, HunkId, HunkStatus, NewNote, NoteId, NoteKind, RejectReason, SessionKey,
    TurnId, agent_changes, session_conversations,
};
use agent_symbols::{ExpectedLine, SymbolSession};
use anyhow::{Context as _, Result};
use editor::{Editor, EditorEvent};
use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, SharedString, Subscription,
    TaskExt as _, Window,
};
use util::ResultExt as _;

use super::{
    ReviewPanel, is_actionable,
    turns::{changed_row, symbol_heading},
};
use crate::review_scene::RejectionScene;

/// The symbol around a change, as the ledger names it and as a heading shows it.
#[derive(Clone)]
pub(super) struct HunkSymbol {
    name: String,
    pub(super) heading: SharedString,
}

/// A change the person rejected in this tab. Its card stays, to undo it or say why.
pub(super) struct RejectedHunk {
    pub(super) hunk: AgentHunk,
    decision: DecisionId,
    turn: Option<TurnId>,
    /// Made by the next render, which has a window.
    input: Option<(Entity<Editor>, Subscription)>,
    saved: Option<SavedReason>,
    saving: bool,
    error: Option<SharedString>,
}

#[derive(Clone)]
struct SavedReason {
    text: String,
    note: NoteId,
}

struct NewReason {
    decision: DecisionId,
    hunk: AgentHunk,
    abs_path: std::path::PathBuf,
    project_root: std::path::PathBuf,
    symbol: Option<String>,
    turn: Option<TurnId>,
    text: String,
    replaces: Option<NoteId>,
}

async fn forget_reason(session: &SessionKey, note: NoteId, cx: &mut gpui::AsyncApp) -> Result<()> {
    let forgotten = cx.update(|cx| {
        if let Some(conversations) = session_conversations(cx) {
            conversations.withdraw_reject_reason(session, note, cx);
        }
        agent_changes(cx).map(|tracker| tracker.read(cx).forget_note(note, cx))
    });
    match forgotten {
        Some(forgotten) => forgotten.await,
        None => Ok(()),
    }
}

/// Keeps the reason for later agents, then gives it to the agent that made the change. The error
/// is what stopped the second step, which leaves the reason kept.
async fn store_reason(
    reason: NewReason,
    cx: &mut gpui::AsyncApp,
) -> Result<(Option<NoteId>, Option<anyhow::Error>)> {
    let session = reason.hunk.session.clone();
    let explained = cx.update(|cx| {
        agent_changes(cx).map(|tracker| {
            tracker.read(cx).explain_reject(
                reason.decision,
                reason.hunk.id,
                reason.text.clone(),
                cx,
            )
        })
    });
    if let Some(Err(error)) = futures::future::OptionFuture::from(explained).await {
        // The history only feeds the person's own rules, so the agent is still told.
        log::error!("could not keep a reject reason in the history: {error:#}");
    }
    if let Some(note) = reason.replaces {
        forget_reason(&session, note, cx).await?;
    }
    if reason.text.is_empty() {
        return Ok((None, None));
    }
    let path = reason.hunk.path.path.as_unix_str().to_owned();
    let symbol = reason.symbol.unwrap_or_else(|| path.clone());
    let note = NewNote {
        project_root: reason.project_root,
        symbol_path: symbol.clone(),
        abs_path: reason.abs_path,
        kind: NoteKind::RejectReason,
        body: reason.text.clone(),
        session: Some(session.clone()),
        turn: reason.turn,
    };
    let note = cx
        .update(|cx| agent_changes(cx).map(|tracker| tracker.read(cx).add_note(note, cx)))
        .context("the review was turned off")?
        .await?;
    let told = cx.update(|cx| {
        session_conversations(cx).map(|conversations| {
            conversations.tell_reject_reason(
                &session,
                RejectReason {
                    note,
                    path,
                    symbol,
                    reason: reason.text,
                },
                cx,
            )
        })
    });
    let not_told = match told {
        Some(told) => told.await.err(),
        None => Some(anyhow::anyhow!("agent chats are turned off")),
    };
    Ok((Some(note), not_told))
}

impl ReviewPanel {
    pub(super) fn keep_rejected(
        &mut self,
        mut hunk: AgentHunk,
        decision: DecisionId,
        cx: &mut Context<Self>,
    ) {
        hunk.status = HunkStatus::Rejected;
        self.rejected.retain(|card| card.hunk.id != hunk.id);
        self.rejected.push(RejectedHunk {
            turn: self.turns.selected,
            hunk,
            decision,
            input: None,
            saved: None,
            saving: false,
            error: None,
        });
        cx.notify();
    }

    /// Cards of the turn and session on show.
    pub(super) fn rejected_hunks(&self) -> impl Iterator<Item = &RejectedHunk> {
        self.rejected.iter().filter(|card| {
            self.session_filter
                .as_deref()
                .is_none_or(|id| card.hunk.session.session_id.as_ref() == id)
                && self
                    .turns
                    .selected
                    .is_none_or(|turn| card.turn == Some(turn))
        })
    }

    pub(super) fn is_rejected_card(&self, id: HunkId) -> bool {
        self.rejected.iter().any(|card| card.hunk.id == id)
    }

    pub(super) fn reason_input(
        &mut self,
        id: HunkId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Editor>> {
        let card = self.rejected.iter_mut().find(|card| card.hunk.id == id)?;
        if let Some((input, _)) = &card.input {
            return Some(input.clone());
        }
        let input = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&ui_text::text!("Why? Optional"), window, cx);
            editor.set_show_gutter(false, cx);
            editor
        });
        let subscription = cx.subscribe(&input, move |panel, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::Blurred) {
                panel.save_reason(id, cx);
            }
        });
        card.input = Some((input.clone(), subscription));
        Some(input)
    }

    pub(super) fn rejection_scene(&self, id: HunkId) -> Option<RejectionScene> {
        let card = self.rejected.iter().find(|card| card.hunk.id == id)?;
        let symbol = match self.symbols.get(&card.hunk.id) {
            Some(Some(symbol)) => symbol.name.clone().into(),
            _ => card
                .hunk
                .path
                .path
                .file_name()
                .map(|name| name.to_owned().into())
                .unwrap_or_default(),
        };
        Some(RejectionScene {
            symbol,
            status: card.error.clone().or_else(|| {
                card.saved
                    .as_ref()
                    .map(|_| ui_text::text!("Saved. The agent gets it with your next message."))
            }),
            failed: card.error.is_some(),
        })
    }

    /// Enter in one of the tab's inputs.
    pub(super) fn confirm_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.note_interaction();
        let focused = |editor: &Entity<Editor>, window: &Window, cx: &App| {
            editor.focus_handle(cx).is_focused(window)
        };
        if focused(&self.feedback_editor, window, cx) {
            self.send_feedback(window, cx);
            cx.notify();
            return;
        }
        let answered = self
            .rejected
            .iter()
            .find(|card| {
                card.input
                    .as_ref()
                    .is_some_and(|(input, _)| focused(input, window, cx))
            })
            .map(|card| card.hunk.id);
        match answered {
            Some(id) => {
                self.save_reason(id, cx);
                window.focus(&self.focus_handle, cx);
            }
            None => cx.propagate(),
        }
    }

    fn new_reason(&self, card: &RejectedHunk, cx: &App) -> Result<Option<NewReason>> {
        let Some((input, _)) = &card.input else {
            return Ok(None);
        };
        let text = input.read(cx).text(cx).trim().to_owned();
        let saved = card.saved.as_ref().map(|saved| saved.text.as_str());
        if text == saved.unwrap_or_default() {
            return Ok(None);
        }
        let workspace = self.workspace.upgrade().context("the window is closed")?;
        let project = workspace.read(cx).project().read(cx);
        let path = &card.hunk.path;
        Ok(Some(NewReason {
            decision: card.decision,
            abs_path: project
                .absolute_path(path, cx)
                .context("the file is not in this project any more")?,
            project_root: project
                .worktree_for_id(path.worktree_id, cx)
                .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                .context("the file is not in this project any more")?,
            symbol: self
                .symbols
                .get(&card.hunk.id)
                .and_then(Option::as_ref)
                .map(|symbol| symbol.name.clone()),
            hunk: card.hunk.clone(),
            turn: card.turn,
            text,
            replaces: card.saved.as_ref().map(|saved| saved.note),
        }))
    }

    pub(super) fn save_reason(&mut self, id: HunkId, cx: &mut Context<Self>) {
        let Some(card) = self
            .rejected
            .iter()
            .find(|card| card.hunk.id == id && !card.saving)
        else {
            return;
        };
        let reason = self.new_reason(card, cx);
        let Some(card) = self.rejected.iter_mut().find(|card| card.hunk.id == id) else {
            return;
        };
        let reason = match reason {
            Ok(Some(reason)) => reason,
            Ok(None) => return,
            Err(error) => {
                card.error = Some(not_saved(&error));
                cx.notify();
                return;
            }
        };
        card.saving = true;
        card.error = None;
        let text = reason.text.clone();
        let session = reason.hunk.session.clone();
        let save = cx.spawn(async move |panel, cx| {
            let result = store_reason(reason, cx).await;
            let stored = result.as_ref().ok().and_then(|(note, _)| *note);
            let kept = panel.update(cx, |panel, cx| {
                let card = panel.rejected.iter_mut().find(|card| card.hunk.id == id);
                let Some(card) = card else {
                    return false;
                };
                card.saving = false;
                match result {
                    Ok((note, not_told)) => {
                        card.saved = note.map(|note| SavedReason { text, note });
                        card.error = not_told.map(|error| {
                            ui_text::text!(
                                "Saved, but this agent can't be told: {error}",
                                error = format!("{error:#}")
                            )
                        });
                        // The person may have typed on while it was being saved.
                        panel.save_reason(id, cx);
                    }
                    Err(error) => {
                        log::error!("could not save a reject reason: {error:#}");
                        card.error = Some(not_saved(&error));
                    }
                }
                cx.notify();
                true
            });
            // The rejection was undone meanwhile, and its reason goes with it.
            if matches!(kept, Ok(false))
                && let Some(note) = stored
            {
                forget_reason(&session, note, cx).await.log_err();
            }
        });
        crate::remember_task(save);
    }

    /// The tab goes away with reasons that were typed but not confirmed.
    pub(super) fn save_open_reasons(&mut self, cx: &mut App) {
        for card in self.rejected.iter().filter(|card| !card.saving) {
            match self.new_reason(card, cx) {
                Ok(Some(reason)) => {
                    let save = cx.spawn(async move |cx| {
                        if let Err(error) = store_reason(reason, cx).await {
                            log::error!("could not save a reject reason: {error:#}");
                        }
                    });
                    crate::remember_task(save);
                }
                Ok(None) => {}
                Err(error) => log::error!("could not save a reject reason: {error:#}"),
            }
        }
    }

    pub(super) fn undo_rejection(&mut self, id: HunkId, cx: &mut Context<Self>) {
        let Some(decision) = self
            .rejected
            .iter()
            .find(|card| card.hunk.id == id)
            .map(|card| card.decision)
        else {
            return;
        };
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        let undo = tracker.update(cx, |tracker, cx| tracker.undo(decision, cx));
        let follow = cx.spawn(async move |panel, cx| {
            let result = undo.await;
            panel
                .update(cx, |panel, cx| {
                    match result {
                        Ok(()) => {
                            panel.undo_history.forget(decision);
                            panel.drop_rejection(id, cx);
                            panel.selected_hunk = Some(id);
                        }
                        Err(error) => {
                            log::error!("could not undo a rejection: {error:#}");
                            if let Some(card) =
                                panel.rejected.iter_mut().find(|card| card.hunk.id == id)
                            {
                                card.error = Some(ui_text::text!(
                                    "Moon couldn't undo this: {error}",
                                    error = format!("{error:#}")
                                ));
                            }
                        }
                    }
                    panel.check_completion(cx);
                    cx.notify();
                })
                .log_err();
            cx.update(crate::schedule_editor_notify);
        });
        crate::remember_task(follow);
    }

    fn drop_rejection(&mut self, id: HunkId, cx: &mut Context<Self>) {
        let Some(index) = self.rejected.iter().position(|card| card.hunk.id == id) else {
            return;
        };
        let card = self.rejected.remove(index);
        if let Some(saved) = card.saved {
            let session = card.hunk.session;
            let forget = cx.spawn(async move |_, cx| {
                if let Err(error) = forget_reason(&session, saved.note, cx).await {
                    log::error!("could not forget a reject reason: {error:#}");
                }
            });
            crate::remember_task(forget);
        }
    }

    /// A rejection can also be undone from the toast, the editor or ⌘Z.
    pub(super) fn drop_restored_rejections(&mut self, cx: &mut Context<Self>) {
        if self.rejected.is_empty() {
            return;
        }
        let restored: Vec<_> = self
            .session_hunks(cx)
            .into_iter()
            .filter(|hunk| is_actionable(&hunk.status) && self.is_rejected_card(hunk.id))
            .map(|hunk| hunk.id)
            .collect();
        for id in restored {
            self.drop_rejection(id, cx);
        }
    }

    /// Looks up what code each change is in, once.
    pub(super) fn find_symbols(&mut self, hunks: &[AgentHunk], cx: &mut Context<Self>) {
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        for hunk in hunks {
            if self.symbols.contains_key(&hunk.id) {
                continue;
            }
            self.symbols.insert(hunk.id, None);
            let Some(workspace) = self.workspace.upgrade() else {
                continue;
            };
            let Some(text) = tracker.read(cx).hunk_text(hunk.id, cx) else {
                continue;
            };
            let project = workspace.read(cx).project().clone();
            let Some(root) = project
                .read(cx)
                .worktree_for_id(hunk.path.worktree_id, cx)
                .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            else {
                continue;
            };
            let resolver = self
                .symbol_session
                .get_or_insert_with(|| SymbolSession::new(&project, cx))
                .resolver()
                .clone();
            let opening =
                project.update(cx, |project, cx| project.open_buffer(hunk.path.clone(), cx));
            let id = hunk.id;
            let near = hunk.baseline_range.start.row;
            let path = hunk.path.path.as_unix_str().to_owned();
            cx.spawn(async move |panel, cx| {
                let buffer = opening.await?;
                let file = buffer.read_with(cx, |buffer, _| buffer.text());
                let Some((row, line)) = changed_row(&file, &text.after, near) else {
                    return anyhow::Ok(());
                };
                let expected = ExpectedLine {
                    line: row + 1,
                    text: line,
                    cut: false,
                };
                let found = resolver.enclosing(root, path, vec![expected]).await?;
                let Some(body) = found.into_iter().flatten().next() else {
                    return Ok(());
                };
                panel.update(cx, |panel, cx| {
                    let heading = symbol_heading(&body.symbol.name, &body.lines);
                    panel.symbols.insert(
                        id,
                        Some(HunkSymbol {
                            name: body.symbol.name,
                            heading,
                        }),
                    );
                    cx.notify();
                })
            })
            .detach_and_log_err(cx);
        }
    }

    #[cfg(test)]
    pub(super) fn reason_editor(&self, id: HunkId) -> Option<Entity<Editor>> {
        let card = self.rejected.iter().find(|card| card.hunk.id == id)?;
        card.input.as_ref().map(|(input, _)| input.clone())
    }
}

fn not_saved(error: &anyhow::Error) -> SharedString {
    ui_text::text!(
        "Moon couldn't save the reason: {error}",
        error = format!("{error:#}")
    )
}
