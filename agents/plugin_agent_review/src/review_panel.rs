mod rejections;
#[cfg(test)]
mod turn_tests;
mod turns;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
    time::{Duration, Instant},
};

use agent_changes::{
    AgentHunk, ConflictSource, DecisionId, HunkFilter, HunkId, HunkStatus, Resolution, ReviewEpoch,
    SessionKey, agent_changes,
};
use agent_spi::{SessionHandle, session_directory};
use editor::Editor;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, PromptButton, Render, SharedString, Styled, Subscription, Task, WeakEntity,
    Window, px,
};
use moon_actions::agent_review::{
    AcceptAll, AcceptHunk, CommentHunk, EditHunk, NextFile, NextHunk, OpenReview, PrevFile,
    PrevHunk, RejectAll, RejectHunk, SendFeedback, UndoDecision,
};
use project::ProjectPath;
use ui::{Button, ButtonSize, ButtonStyle, IconName, prelude::*};
use util::ResultExt as _;

use rejections::{HunkSymbol, RejectedHunk};
use turns::TurnReview;

use crate::review_scene::{
    AUTO_CLOSE_DELAY, DiffHunkScene, FileMark, FileRowStatus, HunkHandlers, HunkPhase,
    REVIEW_DONE_TOAST, ReviewBody, ReviewFileRow, ReviewHandlers, ReviewStats, ReviewTabScene,
    SceneHandler, accept_fade_duration, diff_lines, reject_collapse_duration, review_tab,
    transition_progress,
};
use crate::{NextTurn, PrevTurn, UndoRewind};
use workspace::{Workspace, item::Item};

pub(crate) fn register(effects: &mut moon_kernel::EffectScope, cx: &mut App) {
    let workspaces = cx.observe_new::<Workspace>(|workspace, _, _| {
        workspace.register_action(|workspace, action: &OpenReview, window, cx| {
            open_review_tab(workspace, action.session_id.clone(), window, cx);
        });
    });
    effects.retain_subscription(workspaces);
}

/// Review is an editor-area tab (ReviewTab card): ⌘R focuses the open one or adds it to the
/// active pane.
fn open_review_tab(
    workspace: &mut Workspace,
    session_id: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<ReviewPanel> {
    let tab = match workspace.item_of_type::<ReviewPanel>(cx) {
        Some(tab) => tab,
        None => {
            let tab = ReviewPanel::create(cx.weak_entity(), window, cx);
            workspace.add_item_to_active_pane(Box::new(tab.clone()), None, true, window, cx);
            tab
        }
    };
    tab.update(cx, |tab, cx| {
        tab.session_filter = session_id;
        tab.turns.selected = None;
        let hunks = tab.hunks(cx);
        tab.epochs.clear();
        tab.ensure_epochs(&hunks, cx);
        tab.select_first_pending(cx);
        tab.refresh_turns(cx);
        tab.note_interaction();
        tab.had_pending = hunks.iter().any(|hunk| is_actionable(&hunk.status));
    });
    workspace.activate_item(&tab, true, true, window, cx);
    tab
}

fn close_review_tab(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(tab) = workspace.item_of_type::<ReviewPanel>(cx) else {
        return;
    };
    let id = tab.entity_id();
    for pane in workspace.panes().to_vec() {
        pane.update(cx, |pane, cx| {
            if pane.index_for_item(&tab).is_some() {
                pane.close_item_by_id(id, workspace::SaveIntent::Skip, window, cx)
                    .detach_and_log_err(cx);
            }
        });
    }
}

#[derive(Default)]
struct ReviewUndoHistory {
    next_action_id: u64,
    latest_action_id: u64,
    latest_action: Option<(u64, Vec<DecisionId>)>,
}

impl ReviewUndoHistory {
    fn begin_action(&mut self) -> u64 {
        self.next_action_id += 1;
        self.next_action_id
    }

    fn record(&mut self, action_id: u64, decision: DecisionId) {
        if action_id < self.latest_action_id {
            return;
        }
        if action_id > self.latest_action_id {
            self.latest_action_id = action_id;
            self.latest_action = Some((action_id, Vec::new()));
        }
        match &mut self.latest_action {
            Some((latest_action_id, decisions)) if *latest_action_id == action_id => {
                if !decisions.contains(&decision) {
                    decisions.push(decision);
                }
            }
            Some((latest_action_id, _)) if *latest_action_id > action_id => {}
            _ => self.latest_action = Some((action_id, vec![decision])),
        }
    }

    fn record_all(&mut self, action_id: u64, decisions: impl IntoIterator<Item = DecisionId>) {
        for decision in decisions {
            self.record(action_id, decision);
        }
    }

    fn take_latest_in_undo_order(&mut self) -> Option<(u64, Vec<DecisionId>)> {
        let (action_id, mut decisions) = self.latest_action.take()?;
        decisions.reverse();
        Some((action_id, decisions))
    }

    /// `decision` was undone on its own.
    fn forget(&mut self, decision: DecisionId) {
        if let Some((_, decisions)) = &mut self.latest_action {
            decisions.retain(|known| *known != decision);
            if decisions.is_empty() {
                self.latest_action = None;
            }
        }
    }
}

pub(crate) fn reject_groups(
    hunks: &[AgentHunk],
    pending: Vec<AgentHunk>,
    epochs: &HashMap<SessionKey, ReviewEpoch>,
) -> Vec<(ReviewEpoch, Vec<HunkId>)> {
    let approved: std::collections::HashSet<_> = hunks
        .iter()
        .filter(|hunk| hunk.status == HunkStatus::Pending)
        .map(|hunk| (hunk.session.clone(), hunk.id))
        .collect();
    // The panel sorts by line number. Only the tracker retains file layer order.
    let mut groups: Vec<(ReviewEpoch, Vec<HunkId>)> = Vec::new();
    for hunk in pending {
        let Some(&epoch) = epochs.get(&hunk.session) else {
            continue;
        };
        if !approved.contains(&(hunk.session, hunk.id)) {
            continue;
        }
        if let Some((previous, ids)) = groups.last_mut()
            && *previous == epoch
        {
            ids.push(hunk.id);
        } else {
            groups.push((epoch, vec![hunk.id]));
        }
    }
    groups
}

// The disk backend snapshots all layers when the task is created, not when it is polled.
pub(crate) async fn reject_layers(
    tracker: &Entity<agent_changes::AgentChangeTracker>,
    groups: Vec<(ReviewEpoch, Vec<HunkId>)>,
    cx: &mut gpui::AsyncApp,
) -> (Vec<DecisionId>, Option<String>) {
    let mut decisions = Vec::new();
    for (epoch, ids) in groups {
        match tracker
            .update(cx, |tracker, cx| tracker.reject(epoch, &ids, cx))
            .await
        {
            Ok(decision) => decisions.push(decision),
            Err(error) => {
                log::error!("reject all review hunks failed: {error:#}");
                return (
                    decisions,
                    Some(format!(
                        "Reject All stopped. Review the remaining changes and try again. {error:#}"
                    )),
                );
            }
        }
    }
    (decisions, None)
}

async fn undo_layers(
    tracker: &Entity<agent_changes::AgentChangeTracker>,
    decisions: Vec<DecisionId>,
    cx: &mut gpui::AsyncApp,
) -> (Vec<DecisionId>, Option<String>) {
    let mut pending = decisions.into_iter();
    while let Some(decision) = pending.next() {
        if let Err(error) = tracker
            .update(cx, |tracker, cx| tracker.undo(decision, cx))
            .await
        {
            log::error!("undo review decision failed: {error:#}");
            let mut remaining: Vec<_> = pending.rev().collect();
            remaining.push(decision);
            return (
                remaining,
                Some(format!(
                    "Undo stopped. Check the file before retrying. {error:#}"
                )),
            );
        }
    }
    (Vec::new(), None)
}

pub(crate) struct ReviewPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    selected_path: Option<ProjectPath>,
    selected_hunk: Option<HunkId>,
    session_filter: Option<String>,
    epochs: HashMap<SessionKey, ReviewEpoch>,
    undo_history: ReviewUndoHistory,
    batch_running: bool,
    batch_error: Option<String>,
    feedback_editor: Entity<Editor>,
    feedback_hunk: Option<HunkId>,
    tracker_subscription: Option<Subscription>,
    actionable_seen: HashSet<HunkId>,
    transitions: HashMap<HunkId, Instant>,
    had_pending: bool,
    auto_close: Option<Task<()>>,
    close_requested: bool,
    window_handle: Option<AnyWindowHandle>,
    turns: TurnReview,
    rejected: Vec<RejectedHunk>,
    /// `None` for a change outside every symbol, or while the lookup runs.
    symbols: HashMap<HunkId, Option<HunkSymbol>>,
    symbol_session: Option<agent_symbols::SymbolSession>,
}

impl ReviewPanel {
    fn new(
        workspace: WeakEntity<Workspace>,
        feedback_editor: Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            workspace,
            focus_handle: cx.focus_handle(),
            selected_path: None,
            selected_hunk: None,
            session_filter: None,
            epochs: HashMap::new(),
            undo_history: ReviewUndoHistory::default(),
            batch_running: false,
            batch_error: None,
            feedback_editor,
            feedback_hunk: None,
            tracker_subscription: None,
            actionable_seen: HashSet::new(),
            transitions: HashMap::new(),
            had_pending: false,
            auto_close: None,
            close_requested: false,
            window_handle: None,
            turns: TurnReview::default(),
            rejected: Vec::new(),
            symbols: HashMap::new(),
            symbol_session: None,
        }
    }

    fn create(
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let feedback_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Comment on this change", window, cx);
            editor.set_show_gutter(false, cx);
            editor
        });
        let panel = cx.new(|cx| {
            cx.on_release(|panel: &mut Self, cx| panel.save_open_reasons(cx))
                .detach();
            Self::new(workspace, feedback_editor, cx)
        });
        if let Some(tracker) = agent_changes(cx) {
            let weak_panel = panel.downgrade();
            let subscription = cx.subscribe(
                &tracker,
                move |_, _, event: &agent_changes::ChangeEvent, cx| {
                    weak_panel
                        .update(cx, |panel, cx| panel.tracker_changed(event, cx))
                        .log_err();
                },
            );
            panel.update(cx, |panel, _| {
                panel.tracker_subscription = Some(subscription)
            });
        }
        panel
    }

    /// Any key or pointer input in the tab keeps it open.
    fn note_interaction(&mut self) {
        self.auto_close = None;
    }

    #[cfg(test)]
    fn auto_close_pending(&self) -> bool {
        self.auto_close.is_some() && !self.close_requested
    }

    /// Once the last hunk is decided the tab says so and closes itself after
    /// [`AUTO_CLOSE_DELAY`], unless the person touches it first.
    fn check_completion(&mut self, cx: &mut Context<Self>) {
        let hunks = self.session_hunks(cx);
        if hunks.iter().any(|hunk| is_actionable(&hunk.status)) {
            self.had_pending = true;
            self.close_requested = false;
            self.auto_close = None;
            return;
        }
        if !self.had_pending {
            return;
        }
        self.had_pending = false;
        if hunks
            .iter()
            .any(|hunk| matches!(hunk.status, HunkStatus::Accepted))
        {
            workspace_spi::post_notice(
                cx,
                workspace_spi::Notice {
                    source: workspace_spi::NoticeSource::Moon,
                    kind: workspace_spi::NoticeKind::Success,
                    title: REVIEW_DONE_TOAST.into(),
                    body: None,
                    actions: Default::default(),
                    dedupe_key: Some("agent.review.done".into()),
                    target: None,
                    created_at: Instant::now(),
                },
            );
        }
        // A rejected change still offers to say why.
        if !self.rejected.is_empty() {
            return;
        }
        let window_handle = self.window_handle;
        let workspace = self.workspace.clone();
        self.close_requested = false;
        self.auto_close = Some(cx.spawn(async move |panel, cx| {
            cx.background_executor().timer(AUTO_CLOSE_DELAY).await;
            let marked = panel.update(cx, |panel, cx| {
                panel.close_requested = true;
                cx.notify();
            });
            if marked.is_err() {
                return;
            }
            let Some(window_handle) = window_handle else {
                return;
            };
            cx.update_window(window_handle, |_, window, cx| {
                workspace
                    .update(cx, |workspace, cx| close_review_tab(workspace, window, cx))
                    .log_err();
            })
            .log_err();
        }));
    }

    fn handler(
        cx: &mut Context<Self>,
        callback: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> SceneHandler {
        let panel = cx.weak_entity();
        Rc::new(move |window, cx| {
            panel
                .update(cx, |panel, cx| {
                    panel.note_interaction();
                    callback(panel, window, cx);
                })
                .log_err();
        })
    }

    /// E: the Review tab has no inline editor for a hunk, so the file opens at the hunk and the
    /// hunk stays pending until it is accepted.
    fn edit_hunk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hunk) = self.selected_actionable_hunk(cx) else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let Some(open) = workspace
                .update(cx, |workspace, cx| {
                    workspace.open_path(hunk.path.clone(), None, true, window, cx)
                })
                .log_err()
            else {
                return;
            };
            let range = hunk.current_range.clone();
            window
                .spawn(cx, async move |cx| {
                    let item = open.await?;
                    if let Some(editor) = item.downcast::<Editor>() {
                        editor.update_in(cx, |editor, window, cx| {
                            editor.select_buffer_range(range, window, cx);
                        })?;
                    }
                    anyhow::Ok(())
                })
                .detach_and_log_err(cx);
        });
    }

    fn select_first_pending(&mut self, cx: &App) {
        let hunks = self.hunks(cx);
        if let Some(hunk) = preferred_hunk(hunks.as_slice()) {
            self.selected_path = Some(hunk.path.clone());
            self.selected_hunk = Some(hunk.id);
        } else {
            self.selected_path = None;
            self.selected_hunk = None;
        }
    }

    fn ensure_epochs(&mut self, hunks: &[AgentHunk], cx: &mut App) {
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        for hunk in hunks {
            if !self.epochs.contains_key(&hunk.session) {
                let session = hunk.session.clone();
                let epoch =
                    tracker.update(cx, |tracker, cx| tracker.open_review_epoch(session, cx));
                self.epochs.insert(hunk.session.clone(), epoch);
            }
        }
    }

    fn accept_all(&mut self, hunks: &[AgentHunk], cx: &mut Context<Self>) {
        if self.batch_running {
            return;
        }
        self.ensure_epochs(hunks, cx);
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        let mut grouped: Vec<(SessionKey, Vec<HunkId>)> = Vec::new();
        for hunk in hunks {
            if !matches!(hunk.status, HunkStatus::Pending) {
                continue;
            }
            if let Some((_, ids)) = grouped
                .iter_mut()
                .find(|(session, _)| session == &hunk.session)
            {
                ids.push(hunk.id);
            } else {
                grouped.push((hunk.session.clone(), vec![hunk.id]));
            }
        }
        let action_id = self.undo_history.begin_action();
        let mut decisions = Vec::new();
        for (session, ids) in grouped {
            let Some(epoch) = self.epochs.get(&session).copied() else {
                continue;
            };
            match tracker.update(cx, |tracker, cx| tracker.accept(epoch, &ids, cx)) {
                Ok(decision) => decisions.push(decision),
                Err(error) => log::error!("accept all review hunks failed: {error:#}"),
            }
        }
        self.undo_history.record_all(action_id, decisions);
        crate::schedule_editor_notify(cx);
        self.check_completion(cx);
        cx.notify();
    }

    fn reject_all(&mut self, hunks: &[AgentHunk], cx: &mut Context<Self>) {
        if self.batch_running {
            return;
        }
        self.ensure_epochs(hunks, cx);
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        let groups = reject_groups(
            hunks,
            tracker.read(cx).hunks(HunkFilter::PendingOnly, cx),
            &self.epochs,
        );
        if groups.is_empty() {
            return;
        }
        self.batch_error = None;
        self.batch_running = true;
        let action_id = self.undo_history.begin_action();
        let panel = cx.weak_entity();
        let follow = cx.spawn(async move |_, cx| {
            let (decisions, error) = reject_layers(&tracker, groups, cx).await;
            cx.update(|cx| {
                if let Some(&decision) = decisions.last() {
                    super::offer_undo(decision, cx);
                }
                if let Err(error) = panel.update(cx, |panel, cx| {
                    panel.batch_running = false;
                    panel.batch_error = error;
                    cx.notify();
                    panel.undo_history.record_all(action_id, decisions);
                    panel.check_completion(cx);
                }) {
                    log::error!("record reject all undo state failed: {error:#}");
                }
                crate::schedule_editor_notify(cx);
            });
        });
        super::remember_task(follow);
    }

    fn confirm_reject_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.batch_running {
            return;
        }
        let hunks = self.hunks(cx);
        let mut files = Vec::new();
        for hunk in &hunks {
            if matches!(hunk.status, HunkStatus::Pending) && !files.contains(&hunk.path) {
                files.push(hunk.path.clone());
            }
        }
        if files.is_empty() {
            return;
        }
        if !reject_all_needs_confirmation(files.len()) {
            self.reject_all(&hunks, cx);
            return;
        }
        let detail = ui_text::text!(
            "This will reject pending changes across {files} files.",
            files = files.len()
        );
        let answer = window.prompt(
            gpui::PromptLevel::Critical,
            &ui_text::text!("Reject all pending changes?"),
            Some(&detail),
            &[
                PromptButton::new(ui_text::text!("Reject all")),
                PromptButton::cancel(ui_text::text!("Cancel")),
            ],
            cx,
        );
        let panel = cx.weak_entity();
        let task = cx.spawn(async move |_, cx| match answer.await {
            Ok(0) => {
                if let Err(error) = panel.update(cx, |panel, cx| {
                    panel.reject_all(&hunks, cx);
                }) {
                    log::error!("reject all review hunks failed: {error:#}");
                }
            }
            Ok(_) => {}
            Err(error) => log::error!("reject all confirmation failed: {error:#}"),
        });
        super::remember_task(task);
    }

    fn undo_review(&mut self, cx: &mut Context<Self>) {
        if self.batch_running {
            return;
        }
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        let Some((action_id, decisions)) = self.undo_history.take_latest_in_undo_order() else {
            return;
        };
        self.batch_error = None;
        self.batch_running = true;
        let panel = cx.weak_entity();
        let follow = cx.spawn(async move |_, cx| {
            let (remaining, error) = undo_layers(&tracker, decisions, cx).await;
            cx.update(|cx| {
                if let Err(error) = panel.update(cx, |panel, cx| {
                    panel.batch_running = false;
                    panel.batch_error = error;
                    panel.undo_history.record_all(action_id, remaining);
                    panel.check_completion(cx);
                    cx.notify();
                }) {
                    log::error!("restore review undo state failed: {error:#}");
                }
                crate::schedule_editor_notify(cx);
            });
        });
        super::remember_task(follow);
    }

    fn send_feedback(&mut self, window: &mut Window, cx: &mut App) {
        let feedback = self.feedback_editor.read(cx).text(cx);
        if feedback.trim().is_empty() {
            return;
        }
        let Some(hunk_id) = self.feedback_hunk else {
            return;
        };
        let Some(hunk) = self.hunks(cx).into_iter().find(|hunk| hunk.id == hunk_id) else {
            log::error!("cannot send review feedback: the target hunk is no longer available");
            return;
        };
        let Some(directory) = session_directory(cx) else {
            log::error!("cannot send review feedback: agent session directory is unavailable");
            return;
        };
        let api = directory.read(cx).0.clone();
        let session = SessionHandle(hunk.session.session_id.clone());
        if !api
            .sessions(cx)
            .iter()
            .any(|candidate| candidate.handle == session)
        {
            log::error!("cannot send review feedback: agent session is no longer available");
            return;
        }
        let message = format!(
            "Review feedback for {} (hunk {}):\n{}",
            hunk.path.path.as_ref().as_unix_str(),
            hunk.id.0,
            feedback.trim()
        );
        api.send_message(&session, message, cx);
        self.feedback_editor.update(cx, |editor, cx| {
            editor.set_text("", window, cx);
        });
        self.feedback_hunk = None;
        window.focus(&self.focus_handle, cx);
    }

    fn navigate(&mut self, next: bool, cx: &App) {
        let hunks = self.hunks(cx);
        let actionable: Vec<_> = hunks
            .iter()
            .filter(|hunk| is_actionable(&hunk.status))
            .collect();
        if actionable.is_empty() {
            return;
        }
        let current_index = self
            .selected_hunk
            .and_then(|id| actionable.iter().position(|hunk| hunk.id == id));
        let target_index = match (current_index, next) {
            (Some(index), true) => (index + 1) % actionable.len(),
            (Some(index), false) => (index + actionable.len() - 1) % actionable.len(),
            // Nothing is left in this file, so go on from it.
            (None, true) => actionable
                .iter()
                .position(|hunk| Some(&hunk.path) >= self.selected_path.as_ref())
                .unwrap_or(0),
            (None, false) => actionable
                .iter()
                .rposition(|hunk| Some(&hunk.path) <= self.selected_path.as_ref())
                .unwrap_or(actionable.len() - 1),
        };
        if let Some(target) = actionable.get(target_index) {
            self.selected_hunk = Some(target.id);
            self.selected_path = Some(target.path.clone());
        }
    }

    fn navigate_file(&mut self, next: bool, cx: &App) {
        let hunks = self.hunks(cx);
        let mut files: Vec<_> = hunks.iter().map(|hunk| hunk.path.clone()).collect();
        files.dedup();
        if files.is_empty() {
            return;
        }
        let current_index = self
            .selected_path
            .as_ref()
            .and_then(|path| files.iter().position(|candidate| candidate == path));
        let target_index = match (current_index, next) {
            (Some(index), true) => (index + 1) % files.len(),
            (Some(index), false) => (index + files.len() - 1) % files.len(),
            (None, _) => 0,
        };
        let Some(path) = files.get(target_index) else {
            return;
        };
        self.selected_path = Some(path.clone());
        self.selected_hunk = hunks
            .iter()
            .filter(|hunk| &hunk.path == path)
            .find(|hunk| matches!(hunk.status, HunkStatus::Pending))
            .or_else(|| hunks.iter().find(|hunk| &hunk.path == path))
            .map(|hunk| hunk.id);
    }

    fn selected_actionable_hunk(&self, cx: &App) -> Option<AgentHunk> {
        let hunks = self.hunks(cx);
        self.selected_hunk
            .and_then(|id| hunks.iter().find(|hunk| hunk.id == id))
            .cloned()
            .or_else(|| {
                // Never decide a change of a file that is not in front.
                let in_front: Vec<_> = hunks
                    .into_iter()
                    .filter(|hunk| {
                        self.selected_path
                            .as_ref()
                            .is_none_or(|path| *path == hunk.path)
                    })
                    .collect();
                preferred_hunk(&in_front).cloned()
            })
    }

    fn decide(&mut self, id: HunkId, accept: bool, cx: &mut Context<Self>) {
        if self.batch_running {
            return;
        }
        let Some(hunk) = self.hunks(cx).into_iter().find(|hunk| hunk.id == id) else {
            return;
        };
        if !matches!(hunk.status, HunkStatus::Pending) {
            return;
        }
        let Some(epoch) = self.epochs.get(&hunk.session).copied() else {
            return;
        };
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        self.had_pending = true;
        let next = next_after_decision(&self.hunks(cx), hunk.id).cloned();
        if accept {
            let action_id = self.undo_history.begin_action();
            match tracker.update(cx, |tracker, cx| tracker.accept(epoch, &[hunk.id], cx)) {
                Ok(decision) => {
                    self.undo_history.record(action_id, decision);
                    if let Some(next) = next {
                        self.selected_hunk = Some(next.id);
                        self.selected_path = Some(next.path);
                    }
                }
                Err(error) => log::error!("accept review hunk failed: {error:#}"),
            }
            crate::schedule_editor_notify(cx);
            self.check_completion(cx);
            cx.notify();
        } else {
            let action_id = self.undo_history.begin_action();
            let task = tracker.update(cx, |tracker, cx| tracker.reject(epoch, &[hunk.id], cx));
            let panel = cx.weak_entity();
            let path = hunk.path.clone();
            super::watch_reject_with(task, cx, move |decision, cx| {
                panel
                    .update(cx, |panel, cx| {
                        panel.undo_history.record(action_id, decision);
                        panel.keep_rejected(hunk, decision, cx);
                        // Another file would hide where the person can say why.
                        panel.selected_hunk =
                            next.filter(|next| next.path == path).map(|next| next.id);
                        panel.selected_path = Some(path);
                        panel.check_completion(cx);
                        cx.notify();
                    })
                    .log_err();
            });
        }
    }

    fn resolve(&mut self, id: HunkId, resolution: Resolution, cx: &mut Context<Self>) {
        if self.batch_running {
            return;
        }
        let Some(hunk) = self.hunks(cx).into_iter().find(|hunk| hunk.id == id) else {
            return;
        };
        if matches!(hunk.status, HunkStatus::Conflicted { .. })
            && let Some(epoch) = self.epochs.get(&hunk.session).copied()
            && let Some(tracker) = agent_changes(cx)
        {
            let action_id = self.undo_history.begin_action();
            let task = tracker.update(cx, |tracker, cx| {
                tracker.resolve(epoch, hunk.id, resolution, cx)
            });
            let panel = cx.weak_entity();
            super::watch_resolve_with(task, cx, move |decision, cx| {
                panel
                    .update(cx, |panel, cx| {
                        panel.undo_history.record(action_id, decision);
                        panel.check_completion(cx);
                        cx.notify();
                    })
                    .log_err();
            });
        }
    }
}

impl EventEmitter<()> for ReviewPanel {}

impl Focusable for ReviewPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ReviewPanel {
    fn hunk_phase(
        &mut self,
        hunk: &AgentHunk,
        now: Instant,
        reduce_motion: bool,
    ) -> Option<HunkPhase> {
        let elapsed = self
            .transitions
            .get(&hunk.id)
            .map(|started| now.saturating_duration_since(*started));
        let phase = hunk_phase(&hunk.status, elapsed, reduce_motion);
        if !matches!(
            phase,
            Some(HunkPhase::Accepting { .. } | HunkPhase::Rejecting { .. })
        ) {
            self.transitions.remove(&hunk.id);
        }
        phase
    }

    fn track_transitions(&mut self, hunks: &[AgentHunk], now: Instant) {
        for hunk in hunks {
            if is_actionable(&hunk.status) {
                self.actionable_seen.insert(hunk.id);
                self.transitions.remove(&hunk.id);
            } else if self.actionable_seen.remove(&hunk.id)
                && matches!(hunk.status, HunkStatus::Accepted | HunkStatus::Rejected)
            {
                self.transitions.insert(hunk.id, now);
            }
        }
    }

    fn session_title(&self, hunks: &[AgentHunk], cx: &App) -> SharedString {
        let session = hunks.first().map(|hunk| &hunk.session);
        let Some(session) = session.or(self.turns.session.as_ref()) else {
            return ui_text::text!("Agent changes");
        };
        if hunks.iter().any(|hunk| &hunk.session != session) {
            return ui_text::text!("Agent changes");
        }
        let handle = SessionHandle(session.session_id.clone());
        let title = session_directory(cx).and_then(|directory| {
            let api = directory.read(cx).0.clone();
            api.sessions(cx)
                .into_iter()
                .find(|candidate| candidate.handle == handle)
                .map(|candidate| candidate.title)
        });
        match title {
            Some(title) if !title.is_empty() => title,
            _ if !session.label.is_empty() => session.label.clone(),
            _ => ui_text::text!("Agent changes"),
        }
    }

    fn comment_row(&self, window: &Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let commenting = self.feedback_hunk.is_some()
            || self.feedback_editor.focus_handle(cx).is_focused(window);
        if !commenting {
            return None;
        }
        Some(
            h_flex()
                .flex_none()
                .gap(px(8.0))
                .px(px(20.0))
                .py(px(8.0))
                .child(div().flex_1().min_w_0().child(self.feedback_editor.clone()))
                .child(
                    Button::new("review-cancel-feedback", ui_text::text!("Cancel"))
                        .style(ButtonStyle::Subtle)
                        .color(Color::Muted)
                        .size(ButtonSize::Small)
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.feedback_hunk = None;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("review-send-feedback", ui_text::text!("Send feedback"))
                        .style(ButtonStyle::Secondary)
                        .size(ButtonSize::Small)
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.feedback_hunk.is_none() {
                                this.feedback_hunk =
                                    this.selected_actionable_hunk(cx).map(|hunk| hunk.id);
                            }
                            this.send_feedback(window, cx);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

impl Render for ReviewPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_handle = Some(window.window_handle());
        self.follow_session(cx);
        let hunks = self.hunks(cx);
        self.ensure_epochs(&hunks, cx);
        let now = Instant::now();
        let reduce_motion = ui::reduced(cx);
        self.track_transitions(&hunks, now);
        if hunks.iter().any(|hunk| is_actionable(&hunk.status)) {
            self.had_pending = true;
        }
        let mut files: BTreeMap<ProjectPath, Vec<AgentHunk>> = BTreeMap::new();
        for hunk in hunks.iter().cloned() {
            files.entry(hunk.path.clone()).or_default().push(hunk);
        }
        let rejected: Vec<_> = self
            .rejected_hunks()
            .map(|card| card.hunk.clone())
            .collect();
        for hunk in &rejected {
            files.entry(hunk.path.clone()).or_default();
        }

        let selected_path = self
            .selected_path
            .as_ref()
            .filter(|path| files.contains_key(*path))
            .cloned()
            .or_else(|| preferred_hunk(&hunks).map(|hunk| hunk.path.clone()))
            .or_else(|| files.keys().next().cloned());
        let selected_hunk = self
            .selected_hunk
            .and_then(|id| hunks.iter().find(|hunk| hunk.id == id))
            .filter(|hunk| selected_path.as_ref() == Some(&hunk.path))
            .or_else(|| {
                selected_path.as_ref().and_then(|path| {
                    files
                        .get(path)
                        .and_then(|file_hunks| preferred_hunk(file_hunks))
                })
            })
            .map(|hunk| hunk.id);

        let registry = agent_spi::agent_registry(cx);
        let provider = hunks
            .first()
            .map(|hunk| &hunk.session)
            .or(self.turns.session.as_ref())
            .map(|session| session.provider.clone());
        let agent: SharedString = provider
            .as_ref()
            .map(|provider| registry.display_name(provider))
            .unwrap_or_else(|| ui_text::text!("agents"));
        let agent_icon = provider.as_ref().map(|provider| registry.icon(provider));

        let mut file_rows = Vec::new();
        let mut select_file = Vec::new();
        for (path, file_hunks) in &files {
            let selected = selected_path.as_ref() == Some(path);
            let mark = file_mark(file_hunks.iter().map(|hunk| &hunk.status));
            let status = file_row_status(file_hunks, mark, selected, selected_hunk);
            file_rows.push(ReviewFileRow {
                name: path.path.as_ref().as_unix_str().to_owned().into(),
                mark,
                status,
                selected,
            });
            let path = path.clone();
            let first_hunk = preferred_hunk(file_hunks).map(|hunk| hunk.id);
            select_file.push(Some(Self::handler(cx, move |this, _, cx| {
                this.selected_path = Some(path.clone());
                this.selected_hunk = first_hunk;
                cx.notify();
            })));
        }

        let mut stats = review_stats(&hunks);
        stats.note = self.turns.check_note();
        let mut hunk_scenes = Vec::new();
        let mut hunk_handlers = Vec::new();
        if let Some(file_hunks) = selected_path.as_ref().and_then(|path| files.get(path)) {
            let file_name = selected_path
                .as_ref()
                .and_then(|path| path.path.file_name().map(|name| name.to_owned()))
                .unwrap_or_default();
            let mut file_hunks = file_hunks.clone();
            self.find_symbols(&file_hunks, cx);
            file_hunks.extend(
                rejected
                    .iter()
                    .filter(|card| {
                        selected_path.as_ref() == Some(&card.path)
                            && file_hunks.iter().all(|hunk| hunk.id != card.id)
                    })
                    .cloned()
                    .collect::<Vec<_>>(),
            );
            file_hunks.sort_by_key(|hunk| (hunk.baseline_range.start, hunk.id.0));
            for (index, hunk) in file_hunks.iter().enumerate() {
                let is_card = rejected.iter().any(|card| card.id == hunk.id);
                let phase = self.hunk_phase(hunk, now, reduce_motion);
                let Some(phase) = (if is_card {
                    Some(HunkPhase::Rejected)
                } else {
                    phase
                }) else {
                    continue;
                };
                let rejection = (phase == HunkPhase::Rejected)
                    .then(|| self.rejection_scene(hunk.id))
                    .flatten();
                let reason_input = rejection
                    .as_ref()
                    .and_then(|_| self.reason_input(hunk.id, window, cx));
                let heading = self
                    .symbols
                    .get(&hunk.id)
                    .and_then(Option::as_ref)
                    .map(|symbol| symbol.heading.clone());
                let lines = if matches!(phase, HunkPhase::Accepted | HunkPhase::Rejected) {
                    Vec::new()
                } else {
                    agent_changes(cx)
                        .and_then(|tracker| tracker.read(cx).hunk_text(hunk.id, cx))
                        .map(|text| {
                            diff_lines(&text.before, &text.after, hunk.baseline_range.start.row + 1)
                        })
                        .unwrap_or_default()
                };
                let id = hunk.id;
                hunk_scenes.push(DiffHunkScene {
                    id: format!("review-hunk-{}", id.0).into(),
                    agent: registry.display_name(&hunk.session.provider),
                    agent_icon: Some(registry.icon(&hunk.session.provider)),
                    show_avatar: false,
                    title: hunk_title_in(
                        review_hunk_title(&file_name, index + 1, &hunk.status),
                        heading,
                        &hunk.status,
                    ),
                    stats: None,
                    lines,
                    phase,
                    selected: selected_hunk == Some(id),
                    reduce_motion,
                    rejection,
                });
                hunk_handlers.push(HunkHandlers {
                    accept: Some(Self::handler(cx, move |this, _, cx| {
                        this.decide(id, true, cx)
                    })),
                    reject: Some(Self::handler(cx, move |this, _, cx| {
                        this.decide(id, false, cx)
                    })),
                    keep_mine: Some(Self::handler(cx, move |this, _, cx| {
                        this.resolve(id, Resolution::KeepMine, cx)
                    })),
                    take_agent: Some(Self::handler(cx, move |this, _, cx| {
                        this.resolve(id, Resolution::TakeAgent, cx)
                    })),
                    select: is_actionable(&hunk.status).then(|| {
                        Self::handler(cx, move |this, _, cx| {
                            this.selected_hunk = Some(id);
                            cx.notify();
                        })
                    }),
                    open_review: None,
                    undo: is_card
                        .then(|| Self::handler(cx, move |this, _, cx| this.undo_rejection(id, cx))),
                    reason_input: reason_input.map(Into::into),
                });
            }
        }
        if !self.transitions.is_empty() {
            window.request_animation_frame();
        }

        let any_actionable = hunks.iter().any(|hunk| is_actionable(&hunk.status));
        let settled = !any_actionable && self.transitions.is_empty() && rejected.is_empty();
        let turn = self.turns.selected_turn().filter(|_| settled);
        let body = if let Some(turn) = turn {
            ReviewBody::Turn(if turn.files == 0 {
                ui_text::text!("No changes in turn {turn}.", turn = turn.turn_no)
            } else {
                ui_text::text!(
                    "Turn {turn} has no changes left to review.",
                    turn = turn.turn_no
                )
            })
        } else if hunks.is_empty() && rejected.is_empty() {
            ReviewBody::Empty
        } else if settled {
            ReviewBody::Complete
        } else {
            ReviewBody::Hunks(hunk_scenes)
        };
        let turns = self.turns_scene();
        let mut select_turn = Vec::new();
        for id in self.turns.turns.iter().map(|turn| turn.turn_id) {
            select_turn.push(Some(Self::handler(cx, move |this, _, cx| {
                // A second click shows every turn again.
                let selected = (this.turns.selected != Some(id)).then_some(id);
                this.select_turn(selected, cx);
            })));
        }
        let scene = ReviewTabScene {
            agent,
            agent_icon,
            files: file_rows,
            turns,
            title: self.session_title(&hunks, cx),
            stats,
            why: self.turns.why(),
            check: self.turns.check(),
            body,
            error: self.batch_error.clone().map(SharedString::from),
            hints: ReviewTabScene::default_hints(),
            batch_actions_enabled: !self.batch_running,
        };
        let workspace = self.workspace.clone();
        let handlers = ReviewHandlers {
            accept_all: Some(Self::handler(cx, |this, _, cx| {
                let hunks = this.hunks(cx);
                this.accept_all(&hunks, cx);
            })),
            reject_all: Some(Self::handler(cx, |this, window, cx| {
                this.confirm_reject_all(window, cx);
            })),
            select_file,
            select_turn,
            rewind: Some(Self::handler(cx, |this, window, cx| {
                this.open_rewind_dialog(window, cx);
            })),
            undo_rewind: Some(Rc::new(|_, cx| cx.dispatch_action(&UndoRewind))),
            hunks: hunk_handlers,
            undo: Some(Self::handler(cx, |this, _, cx| this.undo_review(cx))),
            commit: Some(Rc::new(|window, cx| {
                match cx.build_action("git_panel::OpenCommitWithDraft", None) {
                    Ok(action) => window.dispatch_action(action, cx),
                    Err(error) => log::error!("open commit draft action unavailable: {error:#}"),
                }
            })),
            close: Some(Rc::new(move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| close_review_tab(workspace, window, cx))
                    .log_err();
            })),
        };
        let comment_row = self.comment_row(window, cx);
        let content = review_tab(&scene, &handlers, comment_row, cx);

        div()
            .id("agent-review")
            .role(gpui::Role::Region)
            .aria_label("Review agent changes")
            .tab_group()
            .flex()
            .size_full()
            .key_context("ReviewTab")
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(|this, _, _, _| this.note_interaction()))
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.note_interaction()))
            .on_mouse_move(cx.listener(|this, _, _, _| this.note_interaction()))
            .on_action(cx.listener(|this, _: &AcceptHunk, _, cx| {
                this.note_interaction();
                if let Some(hunk) = this.selected_actionable_hunk(cx) {
                    this.decide(hunk.id, true, cx);
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &RejectHunk, _, cx| {
                this.note_interaction();
                if let Some(hunk) = this.selected_actionable_hunk(cx) {
                    this.decide(hunk.id, false, cx);
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &AcceptAll, _, cx| {
                this.note_interaction();
                let hunks = this.hunks(cx);
                this.accept_all(&hunks, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &RejectAll, window, cx| {
                this.note_interaction();
                this.confirm_reject_all(window, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &NextHunk, _, cx| {
                this.note_interaction();
                this.navigate(true, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PrevHunk, _, cx| {
                this.note_interaction();
                this.navigate(false, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NextTurn, _, cx| {
                this.note_interaction();
                this.move_turn(true, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &PrevTurn, _, cx| {
                this.note_interaction();
                this.move_turn(false, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.confirm_input(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextFile, _, cx| {
                this.note_interaction();
                this.navigate_file(true, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PrevFile, _, cx| {
                this.note_interaction();
                this.navigate_file(false, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &UndoDecision, _, cx| {
                this.note_interaction();
                this.undo_review(cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &EditHunk, window, cx| {
                this.note_interaction();
                this.edit_hunk(window, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &CommentHunk, window, cx| {
                this.note_interaction();
                this.feedback_hunk = this.selected_actionable_hunk(cx).map(|hunk| hunk.id);
                window.focus(&this.feedback_editor.focus_handle(cx), cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SendFeedback, window, cx| {
                this.note_interaction();
                if this.feedback_hunk.is_none() {
                    this.feedback_hunk = this.selected_actionable_hunk(cx).map(|hunk| hunk.id);
                }
                this.send_feedback(window, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .child(content)
    }
}

impl Item for ReviewPanel {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Review".into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Diff))
    }
}

fn is_actionable(status: &HunkStatus) -> bool {
    matches!(status, HunkStatus::Pending | HunkStatus::Conflicted { .. })
}

/// "client.rs · hunk 2", with the reason appended when the hunk is in conflict.
pub(crate) fn review_hunk_title(
    file_name: &str,
    number: usize,
    status: &HunkStatus,
) -> SharedString {
    let title = ui_text::text!("{file} · hunk {number}", file = file_name, number = number);
    match status {
        HunkStatus::Conflicted { .. } => format!("{title} · {}", status_label(status)).into(),
        _ => title,
    }
}

fn hunk_title_in(
    title: SharedString,
    symbol: Option<SharedString>,
    status: &HunkStatus,
) -> SharedString {
    match (symbol, status) {
        // The title already ends in the reason of the conflict.
        (None, _) | (_, HunkStatus::Conflicted { .. }) => title,
        (Some(symbol), _) => format!("{title} · {symbol}").into(),
    }
}

/// Reject all asks first whenever it reaches more than one file.
pub(crate) fn reject_all_needs_confirmation(files: usize) -> bool {
    files > 1
}

/// `◐` while any hunk waits for a decision, `✓` once all are decided and at least one was kept.
pub(crate) fn file_mark<'a>(statuses: impl IntoIterator<Item = &'a HunkStatus>) -> FileMark {
    let mut accepted = false;
    for status in statuses {
        if is_actionable(status) || matches!(status, HunkStatus::Applying) {
            return FileMark::Pending;
        }
        accepted |= matches!(status, HunkStatus::Accepted);
    }
    if accepted {
        FileMark::Accepted
    } else {
        FileMark::None
    }
}

fn counts_toward_review(status: &HunkStatus) -> bool {
    !matches!(status, HunkStatus::Rejected | HunkStatus::Stale)
}

fn file_row_status(
    file_hunks: &[AgentHunk],
    mark: FileMark,
    selected: bool,
    selected_hunk: Option<HunkId>,
) -> FileRowStatus {
    match mark {
        FileMark::Accepted => FileRowStatus::Accepted,
        FileMark::None => FileRowStatus::Empty,
        FileMark::Pending => {
            let reviewable: Vec<_> = file_hunks
                .iter()
                .filter(|hunk| counts_toward_review(&hunk.status))
                .collect();
            let position = selected_hunk
                .filter(|_| selected)
                .and_then(|id| reviewable.iter().position(|hunk| hunk.id == id));
            match position {
                Some(index) => FileRowStatus::Position {
                    current: index + 1,
                    total: reviewable.len(),
                },
                None => FileRowStatus::Stats {
                    additions: reviewable.iter().map(|hunk| hunk.additions).sum(),
                    deletions: reviewable.iter().map(|hunk| hunk.deletions).sum(),
                },
            }
        }
    }
}

pub(crate) fn review_stats(hunks: &[AgentHunk]) -> ReviewStats {
    let reviewable: Vec<_> = hunks
        .iter()
        .filter(|hunk| counts_toward_review(&hunk.status))
        .collect();
    ReviewStats {
        files: reviewable
            .iter()
            .map(|hunk| &hunk.path)
            .collect::<HashSet<_>>()
            .len(),
        additions: reviewable.iter().map(|hunk| hunk.additions).sum(),
        deletions: reviewable.iter().map(|hunk| hunk.deletions).sum(),
        note: None,
    }
}

/// The hunk that takes focus once `decided` leaves the queue: the next one waiting below it, or
/// the first one above when it was the last.
pub(crate) fn next_after_decision(hunks: &[AgentHunk], decided: HunkId) -> Option<&AgentHunk> {
    let index = hunks.iter().position(|hunk| hunk.id == decided)?;
    let (before, after) = hunks.split_at(index);
    after
        .iter()
        .skip(1)
        .chain(before.iter())
        .find(|hunk| is_actionable(&hunk.status))
}

/// Maps a tracker status to what the hunk list shows. `elapsed` is the time since the decision
/// when the panel saw it happen. Rejected and stale hunks leave the list once collapsed.
pub(crate) fn hunk_phase(
    status: &HunkStatus,
    elapsed: Option<Duration>,
    reduce_motion: bool,
) -> Option<HunkPhase> {
    match status {
        HunkStatus::Pending | HunkStatus::Applying => Some(HunkPhase::Pending),
        HunkStatus::Conflicted { .. } => Some(HunkPhase::Conflicted),
        HunkStatus::Accepted => {
            let progress = elapsed.map_or(1.0, |elapsed| {
                transition_progress(elapsed, accept_fade_duration(reduce_motion))
            });
            if progress < 1.0 {
                Some(HunkPhase::Accepting { progress })
            } else {
                Some(HunkPhase::Accepted)
            }
        }
        HunkStatus::Rejected => {
            let progress = transition_progress(elapsed?, reject_collapse_duration(reduce_motion));
            (progress < 1.0).then_some(HunkPhase::Rejecting { progress })
        }
        HunkStatus::Stale => None,
    }
}

fn preferred_hunk(hunks: &[AgentHunk]) -> Option<&AgentHunk> {
    hunks
        .iter()
        .find(|hunk| matches!(hunk.status, HunkStatus::Pending))
        .or_else(|| {
            hunks
                .iter()
                .find(|hunk| matches!(hunk.status, HunkStatus::Conflicted { .. }))
        })
        .or_else(|| hunks.first())
}

fn status_label(status: &HunkStatus) -> SharedString {
    match status {
        HunkStatus::Pending => "Pending".into(),
        HunkStatus::Conflicted {
            by: ConflictSource::Human,
        } => "Edited since".into(),
        HunkStatus::Conflicted {
            by: ConflictSource::Session(_),
        } => "Edited by another agent".into(),
        HunkStatus::Conflicted {
            by: ConflictSource::External,
        } => "Changed outside Moon".into(),
        HunkStatus::Accepted => "Accepted".into(),
        HunkStatus::Rejected => "Rejected".into(),
        HunkStatus::Stale => "Stale".into(),
        HunkStatus::Applying => "Applying".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_hunk(id: u64, worktree: usize, status: HunkStatus) -> AgentHunk {
        AgentHunk {
            id: HunkId(id),
            session: SessionKey {
                session_id: "review".into(),
                provider: "test".into(),
                label: "Add retry to HTTP client".into(),
            },
            path: ProjectPath::root_path(project::WorktreeId::from_usize(worktree)),
            status,
            baseline_range: text::Point::new(id as u32, 0)..text::Point::new(id as u32, 0),
            current_range: text::Anchor::min_max_range_for_buffer(
                text::BufferId::new(id).expect("buffer id"),
            ),
            additions: 3,
            deletions: 1,
            baseline_source: agent_changes::BaselineSource::PreWrite,
            partial: false,
        }
    }

    fn panel_with_pending_hunks(
        count: u64,
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<ReviewPanel>, &mut gpui::VisualTestContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx).expect("start review");
            let backend = crate::review_state()
                .and_then(|state| state.borrow().test_backend.clone())
                .expect("in-memory tracker");
            for id in 1..=count {
                backend
                    .insert_hunk(
                        std::path::PathBuf::from("/tmp/review.txt"),
                        test_hunk(id, 1, HunkStatus::Pending),
                        "before".into(),
                        "after".into(),
                        "after".into(),
                    )
                    .expect("insert hunk");
            }
        });
        let (panel, window_cx) = cx.add_window_view(|window, cx| {
            let feedback_editor = cx.new(|cx| Editor::single_line(window, cx));
            ReviewPanel::new(WeakEntity::new_invalid(), feedback_editor, cx)
        });
        panel.update(window_cx, |panel, cx| {
            let hunks = panel.hunks(cx);
            panel.ensure_epochs(&hunks, cx);
            panel.select_first_pending(cx);
        });
        (panel, window_cx)
    }

    #[test]
    fn review_file_column_is_280_wide() {
        assert_eq!(crate::review_scene::REVIEW_FILE_COLUMN_WIDTH, 280.0);
    }

    #[test]
    fn files_show_the_half_moon_until_every_hunk_is_decided() {
        let conflicted = HunkStatus::Conflicted {
            by: ConflictSource::Human,
        };
        assert_eq!(
            file_mark([&HunkStatus::Pending, &HunkStatus::Accepted]),
            FileMark::Pending
        );
        assert_eq!(file_mark([&conflicted]), FileMark::Pending);
        assert_eq!(
            file_mark([&HunkStatus::Accepted, &HunkStatus::Accepted]),
            FileMark::Accepted
        );
        assert_eq!(
            file_mark([&HunkStatus::Accepted, &HunkStatus::Rejected]),
            FileMark::Accepted
        );
        assert_eq!(file_mark([&HunkStatus::Rejected]), FileMark::None);
        assert_eq!(file_mark([&HunkStatus::Pending]).glyph(), "◐");
        assert_eq!(file_mark([&HunkStatus::Accepted]).glyph(), "✓");
    }

    #[test]
    fn header_stats_count_files_and_lines_still_under_review() {
        let hunks = [
            test_hunk(1, 1, HunkStatus::Pending),
            test_hunk(2, 1, HunkStatus::Accepted),
            test_hunk(3, 2, HunkStatus::Pending),
            test_hunk(4, 3, HunkStatus::Rejected),
        ];
        let stats = review_stats(&hunks);
        assert_eq!(stats.label(), "2 files · +9 −3");
        assert_eq!(review_stats(&hunks[..1]).label(), "1 file · +3 −1");
    }

    #[test]
    fn the_selected_file_row_shows_its_position_and_others_their_stats() {
        let hunks = [
            test_hunk(1, 1, HunkStatus::Accepted),
            test_hunk(2, 1, HunkStatus::Pending),
        ];
        assert_eq!(
            file_row_status(&hunks, FileMark::Pending, true, Some(HunkId(2))),
            FileRowStatus::Position {
                current: 2,
                total: 2
            }
        );
        assert_eq!(
            file_row_status(&hunks, FileMark::Pending, false, None),
            FileRowStatus::Stats {
                additions: 6,
                deletions: 2
            }
        );
        assert_eq!(
            file_row_status(&hunks[..1], FileMark::Accepted, false, None),
            FileRowStatus::Accepted
        );
    }

    #[test]
    fn focus_moves_to_the_next_waiting_hunk_and_wraps() {
        let hunks = [
            test_hunk(1, 1, HunkStatus::Pending),
            test_hunk(2, 1, HunkStatus::Accepted),
            test_hunk(3, 1, HunkStatus::Pending),
        ];
        assert_eq!(
            next_after_decision(&hunks, HunkId(1)).map(|hunk| hunk.id),
            Some(HunkId(3))
        );
        assert_eq!(
            next_after_decision(&hunks, HunkId(3)).map(|hunk| hunk.id),
            Some(HunkId(1))
        );
        assert_eq!(
            next_after_decision(&hunks[..2], HunkId(1)).map(|hunk| hunk.id),
            None
        );
    }

    #[test]
    fn accepted_hunks_fade_for_400ms_and_rejected_ones_collapse_for_240ms() {
        let milliseconds = Duration::from_millis;
        assert_eq!(
            hunk_phase(&HunkStatus::Accepted, Some(milliseconds(200)), false),
            Some(HunkPhase::Accepting { progress: 0.5 })
        );
        assert_eq!(
            hunk_phase(&HunkStatus::Accepted, Some(milliseconds(400)), false),
            Some(HunkPhase::Accepted)
        );
        assert_eq!(
            hunk_phase(&HunkStatus::Accepted, None, false),
            Some(HunkPhase::Accepted)
        );
        assert_eq!(
            hunk_phase(&HunkStatus::Rejected, Some(milliseconds(120)), false),
            Some(HunkPhase::Rejecting { progress: 0.5 })
        );
        assert_eq!(
            hunk_phase(&HunkStatus::Rejected, Some(milliseconds(240)), false),
            None
        );
        assert_eq!(hunk_phase(&HunkStatus::Rejected, None, false), None);
        assert_eq!(
            hunk_phase(&HunkStatus::Pending, None, false),
            Some(HunkPhase::Pending)
        );
    }

    #[test]
    fn reduce_motion_ends_both_transitions_after_120ms() {
        let milliseconds = Duration::from_millis;
        assert_eq!(
            hunk_phase(&HunkStatus::Accepted, Some(milliseconds(60)), true),
            Some(HunkPhase::Accepting { progress: 0.5 })
        );
        assert_eq!(
            hunk_phase(&HunkStatus::Accepted, Some(milliseconds(120)), true),
            Some(HunkPhase::Accepted)
        );
        assert_eq!(
            hunk_phase(&HunkStatus::Rejected, Some(milliseconds(120)), true),
            None
        );
    }

    #[test]
    fn reject_all_asks_first_only_across_files() {
        assert!(!reject_all_needs_confirmation(1));
        assert!(reject_all_needs_confirmation(2));
    }

    #[test]
    fn conflicted_hunks_carry_the_reason_in_their_title() {
        assert_eq!(
            review_hunk_title("client.rs", 2, &HunkStatus::Pending).as_ref(),
            "client.rs · hunk 2"
        );
        assert_eq!(
            review_hunk_title(
                "client.rs",
                2,
                &HunkStatus::Conflicted {
                    by: ConflictSource::Human
                }
            )
            .as_ref(),
            "client.rs · hunk 2 · Edited since"
        );
    }

    #[gpui::test]
    async fn accepting_a_hunk_moves_the_selection_to_the_next_one(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = panel_with_pending_hunks(3, cx);
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.selected_hunk, Some(HunkId(1)));
            panel.decide(HunkId(1), true, cx);
            assert_eq!(panel.selected_hunk, Some(HunkId(2)));
            assert!(!panel.auto_close_pending());
            panel.decide(HunkId(2), true, cx);
            assert_eq!(panel.selected_hunk, Some(HunkId(3)));
            assert!(!panel.auto_close_pending());
        });
    }

    #[gpui::test]
    async fn the_tab_closes_two_seconds_after_the_last_decision(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = panel_with_pending_hunks(2, cx);
        panel.update(cx, |panel, cx| {
            panel.decide(HunkId(1), true, cx);
            assert!(!panel.auto_close_pending(), "one hunk is still waiting");
        });
        cx.executor().advance_clock(AUTO_CLOSE_DELAY * 2);
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            assert!(!panel.close_requested);
            panel.decide(HunkId(2), true, cx);
            assert!(panel.auto_close_pending());
        });
        cx.executor()
            .advance_clock(AUTO_CLOSE_DELAY - Duration::from_millis(100));
        cx.run_until_parked();
        panel.update(cx, |panel, _| {
            assert!(panel.auto_close_pending());
            assert!(!panel.close_requested);
        });
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        panel.update(cx, |panel, _| assert!(panel.close_requested));
    }

    /// Roadmap 5i, second half: the hunks a fake agent's writes leave in `agent_changes` are
    /// opened in Review, accepted, announced and the review closes. The first half, from the
    /// prompt to those hunks, is `agent_chat`'s
    /// `fake_agent_flow_from_prompt_through_allow_once_to_the_changes_card`.
    #[gpui::test]
    async fn fake_agent_changes_are_reviewed_accepted_and_the_review_closes(
        cx: &mut gpui::TestAppContext,
    ) {
        use plugin_agent_fake::{FakeHarness, Script, Step};

        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
            crate::init(cx).expect("start review");
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let files = [
            (
                "client.rs",
                "policy.run(|| self.inner.execute(req.clone())).await\n",
            ),
            ("retry.rs", "pub struct RetryPolicy;\n"),
        ];
        FakeHarness::from_script(Script {
            steps: files
                .iter()
                .map(|(name, contents)| Step::Write {
                    path: name.into(),
                    contents: (*contents).into(),
                })
                .collect(),
        })
        .execute(
            directory.path(),
            None,
            agent_spi::AgentMode::Agent,
            agent_spi::CancellationToken::new(),
        )
        .await
        .expect("fake agent writes");

        let session = SessionKey {
            session_id: "flow".into(),
            provider: "fake".into(),
            label: "Add retry with exponential backoff to client.rs".into(),
        };
        // The in-memory tracker does not read the disk, so each file the fake agent wrote is
        // handed to it as the hunk the disk tracker would derive.
        cx.update(|_| {
            let backend = crate::review_state()
                .and_then(|state| state.borrow().test_backend.clone())
                .expect("in-memory tracker");
            for (index, (name, _)) in files.iter().enumerate() {
                let absolute = directory.path().join(name);
                let written = std::fs::read_to_string(&absolute).expect("the agent's file");
                let mut hunk = test_hunk(index as u64 + 1, index + 1, HunkStatus::Pending);
                hunk.session = session.clone();
                backend
                    .insert_hunk(absolute, hunk, String::new(), written.clone(), written)
                    .expect("insert the agent's hunk");
            }
        });

        let project = project::Project::test(project::FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(workspace.item_of_type::<ReviewPanel>(cx).is_none());
            let focus_handle = workspace.focus_handle(cx);
            window.focus(&focus_handle, cx);
        });
        cx.run_until_parked();

        cx.dispatch_action(OpenReview {
            session_id: Some("flow".into()),
        });
        cx.run_until_parked();
        let panel = workspace.read_with(cx, |workspace, cx| {
            assert!(
                !workspace.right_dock().read(cx).is_open(),
                "Review is a tab in the editor area, not a dock panel"
            );
            let panel = workspace
                .active_item_as::<ReviewPanel>(cx)
                .expect("Review opens as the active tab for the session");
            assert_eq!(panel.read(cx).session_filter.as_deref(), Some("flow"));
            panel
        });
        panel.update(cx, |panel, cx| {
            let hunks = panel.hunks(cx);
            assert_eq!(hunks.len(), 2);
            assert!(hunks.iter().all(|hunk| hunk.session == session));
            assert_eq!(review_stats(&hunks).files, 2);
            assert!(!panel.auto_close_pending());
            panel.accept_all(&hunks, cx);
            assert!(
                panel
                    .hunks(cx)
                    .iter()
                    .all(|hunk| matches!(hunk.status, HunkStatus::Accepted))
            );
            assert!(panel.auto_close_pending());
        });
        cx.run_until_parked();
        let announced = cx.update(|_, cx| {
            workspace_spi::with_notices(cx, |notices| {
                notices
                    .values()
                    .filter(|notice| {
                        notice.title.as_ref() == "Changes accepted. They're yours now."
                    })
                    .count()
            })
        });
        assert_eq!(announced, Some(1));

        cx.executor()
            .advance_clock(AUTO_CLOSE_DELAY - Duration::from_millis(100));
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.item_of_type::<ReviewPanel>(cx).is_some());
        });
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| assert!(panel.close_requested));
        workspace.read_with(cx, |workspace, cx| {
            assert!(
                workspace.item_of_type::<ReviewPanel>(cx).is_none(),
                "Review closes two seconds after the last decision"
            );
        });
        assert_eq!(AUTO_CLOSE_DELAY, Duration::from_secs(2));
    }

    #[gpui::test]
    async fn any_interaction_cancels_the_pending_close(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = panel_with_pending_hunks(2, cx);
        panel.update(cx, |panel, cx| {
            let hunks = panel.hunks(cx);
            panel.accept_all(&hunks, cx);
            assert!(panel.auto_close_pending());
        });
        cx.executor().advance_clock(AUTO_CLOSE_DELAY / 2);
        cx.run_until_parked();
        panel.update(cx, |panel, _| {
            panel.note_interaction();
            assert!(!panel.auto_close_pending());
        });
        cx.executor().advance_clock(AUTO_CLOSE_DELAY * 3);
        cx.run_until_parked();
        panel.update(cx, |panel, _| assert!(!panel.close_requested));
    }

    #[gpui::test]
    async fn the_tab_and_every_card_cell_draw(cx: &mut gpui::TestAppContext) {
        use crate::review_scene::{HunkSurface, diff_hunk, diff_hunk_fixture, review_tab_fixture};
        let (panel, cx) = panel_with_pending_hunks(3, cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        panel.update(cx, |panel, cx| {
            assert!(panel.had_pending);
            panel.decide(HunkId(1), true, cx);
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        panel.update(cx, |panel, _| {
            assert!(panel.transitions.contains_key(&HunkId(1)));
        });
        struct CardCells;
        impl Render for CardCells {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let phases = [
                    HunkPhase::Pending,
                    HunkPhase::Conflicted,
                    HunkPhase::Accepting { progress: 0.5 },
                    HunkPhase::Accepted,
                    HunkPhase::Rejecting { progress: 0.5 },
                ];
                let mut cells = v_flex();
                for (index, phase) in phases.into_iter().enumerate() {
                    let mut scene = diff_hunk_fixture(phase);
                    scene.id = format!("cell-{index}").into();
                    cells = cells.child(diff_hunk(
                        &scene,
                        &HunkHandlers::default(),
                        HunkSurface::Editor,
                        cx,
                    ));
                }
                cells.child(review_tab(
                    &review_tab_fixture(),
                    &ReviewHandlers::default(),
                    None,
                    cx,
                ))
            }
        }
        let (_cells, cells_cx) = cx.add_window_view(|_, _| CardCells);
        cells_cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
    }

    #[gpui::test]
    async fn review_accessibility_tree_exposes_actions_and_errors(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let (_panel, window_cx) = cx.add_window_view(|window, cx| {
            let feedback_editor = cx.new(|cx| Editor::single_line(window, cx));
            let mut panel = ReviewPanel::new(WeakEntity::new_invalid(), feedback_editor, cx);
            panel.batch_error = Some("Review failed".into());
            panel
        });
        window_cx.activate_accessibility();
        window_cx.run_until_parked();
        let tree = window_cx.update(|window, cx| {
            let _ = window.draw(cx);
            window.debug_a11y_tree_json().expect("accessibility tree")
        });
        let tree: serde_json::Value = serde_json::from_str(&tree).expect("valid tree JSON");
        let nodes = tree["nodes"].as_object().expect("tree nodes");
        let mut semantics: Vec<_> = nodes
            .values()
            .filter_map(|node| {
                let aria = &node["aria"];
                let label = aria["label"].as_str()?;
                matches!(
                    label,
                    "Review agent changes" | "Accept all" | "Reject all" | "Review failed"
                )
                .then(|| {
                    (
                        aria["role"].as_str().unwrap_or_default().to_owned(),
                        label.to_owned(),
                    )
                })
            })
            .collect();
        semantics.sort();
        assert_eq!(
            semantics,
            [
                ("Alert".into(), "Review failed".into()),
                ("Button".into(), "Accept all".into()),
                ("Button".into(), "Reject all".into()),
                ("Region".into(), "Review agent changes".into()),
            ]
        );
    }

    #[gpui::test]
    async fn reject_all_and_undo_restore_two_layers_in_one_file(cx: &mut gpui::TestAppContext) {
        use agent_changes::{
            AgentChangeTracker,
            disk_backend::{DiskBackend, PathResolver},
            ledger::Ledger,
        };
        use std::{fs, path::Path, rc::Rc, sync::Arc};
        struct Resolver;
        impl PathResolver for Resolver {
            fn project_path(&self, _: &Path, _: &App) -> Option<ProjectPath> {
                Some(ProjectPath::root_path(project::WorktreeId::from_usize(1)))
            }
            fn buffer(&self, _: &Path, _: &App) -> Option<text::BufferSnapshot> {
                None
            }
        }
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().expect("test directory");
        let root = directory.path().join("project");
        fs::create_dir(&root).expect("project");
        let root = root.canonicalize().expect("canonical project");
        let path = root.join("test.txt");
        let original = "one\nmiddle\nthree\n";
        let edited = "ONE\nmiddle\nTHREE\n";
        fs::write(&path, original).expect("initial file");
        let ledger = Arc::new(Ledger::open(&directory.path().join("ledger")).expect("open ledger"));
        let restored = DiskBackend::load(&ledger).expect("read ledger");
        let backend = Rc::new(
            cx.update(|cx| DiskBackend::new(ledger, restored, Rc::new(Resolver), cx))
                .expect("backend"),
        );
        let tracker = cx.new(|_| AgentChangeTracker::new(backend.clone()));
        for (name, content) in [("first", "one\nmiddle\nTHREE\n"), ("second", edited)] {
            let session = SessionKey {
                session_id: name.into(),
                provider: "test".into(),
                label: name.into(),
            };
            tracker
                .update(cx, |tracker, cx| {
                    tracker.begin_turn(session.clone(), &[root.clone().into()], cx)
                })
                .await
                .expect("turn");
            tracker
                .update(cx, |tracker, cx| {
                    tracker.capture_baseline(&session, &path, cx)
                })
                .await
                .expect("capture");
            fs::write(&path, content).expect("change");
            tracker.update(cx, |tracker, cx| {
                tracker.record_agent_write(&session, &path, None, cx)
            });
            backend.flushed().await;
        }
        let hunks = tracker.read_with(cx, |tracker, cx| tracker.hunks(HunkFilter::PendingOnly, cx));
        assert_eq!(hunks.len(), 2);
        let epochs = hunks
            .iter()
            .map(|hunk| {
                let epoch = tracker.update(cx, |tracker, cx| {
                    tracker.open_review_epoch(hunk.session.clone(), cx)
                });
                (hunk.session.clone(), epoch)
            })
            .collect();
        let mut displayed = hunks.clone();
        displayed.sort_by_key(|hunk| hunk.baseline_range.start);
        let groups = reject_groups(&displayed, hunks.clone(), &epochs);
        assert_eq!(
            groups.first().map(|(_, ids)| ids.first()),
            Some(hunks.first().map(|hunk| &hunk.id))
        );
        let (decisions, error) = reject_layers(&tracker, groups, &mut cx.to_async()).await;
        assert!(error.is_none(), "{error:?}");
        assert_eq!(decisions.len(), 2);
        assert_eq!(fs::read_to_string(&path).expect("rejected"), original);
        assert_eq!(
            tracker
                .read_with(cx, |tracker, cx| tracker.hunks(HunkFilter::PendingOnly, cx))
                .len(),
            0
        );
        let mut history = ReviewUndoHistory::default();
        let action = history.begin_action();
        history.record_all(action, decisions);
        let (_, decisions) = history.take_latest_in_undo_order().expect("batch undo");

        let (remaining, error) = undo_layers(&tracker, decisions, &mut cx.to_async()).await;
        assert!(error.is_none(), "{error:?}");
        assert!(remaining.is_empty());
        assert_eq!(fs::read_to_string(&path).expect("undone"), edited);
        let restored =
            tracker.read_with(cx, |tracker, cx| tracker.hunks(HunkFilter::PendingOnly, cx));
        assert_eq!(
            restored.iter().map(|hunk| hunk.id).collect::<Vec<_>>(),
            hunks.iter().map(|hunk| hunk.id).collect::<Vec<_>>()
        );
        backend.flushed().await;
    }

    #[gpui::test]
    async fn failed_undo_keeps_the_remaining_decisions_in_retry_order(
        cx: &mut gpui::TestAppContext,
    ) {
        let tracker = cx.new(|_| {
            agent_changes::AgentChangeTracker::new(std::rc::Rc::new(
                agent_changes::in_memory::InMemoryBackend::default(),
            ))
        });
        let (remaining, error) = undo_layers(
            &tracker,
            vec![DecisionId(2), DecisionId(1)],
            &mut cx.to_async(),
        )
        .await;
        assert!(error.is_some());
        assert_eq!(remaining, vec![DecisionId(1), DecisionId(2)]);
    }

    #[test]
    fn first_pending_hunk_is_preferred_over_resolved_hunks() {
        let session = agent_changes::SessionKey {
            session_id: "test".into(),
            provider: "test".into(),
            label: "Test".into(),
        };
        let path = ProjectPath::root_path(project::WorktreeId::from_usize(1));
        let make_hunk = |id, status| AgentHunk {
            id: HunkId(id),
            session: session.clone(),
            path: path.clone(),
            status,
            baseline_range: text::Point::zero()..text::Point::zero(),
            current_range: text::Anchor::min_max_range_for_buffer(
                text::BufferId::new(id).expect("buffer id"),
            ),
            additions: 0,
            deletions: 0,
            baseline_source: agent_changes::BaselineSource::PreWrite,
            partial: false,
        };
        let hunks = [
            make_hunk(1, HunkStatus::Accepted),
            make_hunk(
                2,
                HunkStatus::Conflicted {
                    by: agent_changes::ConflictSource::Human,
                },
            ),
            make_hunk(3, HunkStatus::Pending),
        ];
        assert_eq!(preferred_hunk(&hunks).map(|hunk| hunk.id), Some(HunkId(3)));
        assert_eq!(
            preferred_hunk(&hunks[..2]).map(|hunk| hunk.id),
            Some(HunkId(2))
        );
    }

    #[test]
    fn completed_statuses_are_not_actionable() {
        assert!(!is_actionable(&HunkStatus::Accepted));
        assert!(!is_actionable(&HunkStatus::Rejected));
        assert!(!is_actionable(&HunkStatus::Stale));
        assert!(!is_actionable(&HunkStatus::Applying));
    }

    #[test]
    fn human_changes_are_labeled_as_edited_since() {
        assert_eq!(
            status_label(&HunkStatus::Conflicted {
                by: ConflictSource::Human,
            })
            .as_ref(),
            "Edited since"
        );
    }

    #[test]
    fn undo_history_undoes_only_the_latest_logical_review_action() {
        let mut history = ReviewUndoHistory::default();
        let first_action = history.begin_action();
        history.record_all(first_action, [DecisionId(1), DecisionId(2)]);
        let latest_action = history.begin_action();
        history.record(latest_action, DecisionId(3));

        assert_eq!(
            history.take_latest_in_undo_order(),
            Some((latest_action, vec![DecisionId(3)]))
        );
        assert_eq!(history.take_latest_in_undo_order(), None);
    }

    #[test]
    fn undo_history_reverses_multi_session_decision_order() {
        let mut history = ReviewUndoHistory::default();
        let action_id = history.begin_action();
        history.record_all(action_id, [DecisionId(1), DecisionId(2)]);

        assert_eq!(
            history.take_latest_in_undo_order(),
            Some((action_id, vec![DecisionId(2), DecisionId(1)]))
        );
    }

    #[test]
    fn late_decisions_from_an_older_action_do_not_replace_the_latest_action() {
        let mut history = ReviewUndoHistory::default();
        let older_action = history.begin_action();
        let latest_action = history.begin_action();
        history.record(latest_action, DecisionId(2));
        history.record(older_action, DecisionId(1));
        assert_eq!(
            history.take_latest_in_undo_order(),
            Some((latest_action, vec![DecisionId(2)]))
        );
        history.record(older_action, DecisionId(3));

        assert_eq!(history.take_latest_in_undo_order(), None);
    }
}
