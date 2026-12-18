use std::collections::{BTreeMap, HashMap};

use agent_changes::{
    AgentHunk, ConflictSource, DecisionId, HunkFilter, HunkId, HunkStatus, Resolution, ReviewEpoch,
    SessionKey, agent_changes,
};
use agent_spi::{SessionHandle, session_directory};
use editor::Editor;
use gpui::{
    Action, App, AppContext as _, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, PromptButton, Render, SharedString, Styled, Subscription, WeakEntity,
    Window, px,
};
use moon_actions::agent_review::{
    AcceptAll, AcceptHunk, CommentHunk, NextFile, NextHunk, OpenReview, PrevFile, PrevHunk,
    RejectAll, RejectHunk, SendFeedback, UndoDecision,
};
use project::ProjectPath;
use ui::{Button, ButtonSize, ButtonStyle, IconName, StatusGlyph, StatusGlyphKind, prelude::*};

/// Q24 file column. C-REV-01 (280 vs 220) stays at 220 until product decides otherwise.
pub(crate) const REVIEW_FILE_COLUMN_WIDTH: f32 = 220.0;
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

pub(crate) fn register(effects: &mut moon_kernel::EffectScope, cx: &mut App) {
    workspace_spi::register_panel(effects, cx, ReviewPanel::load);
    workspace_spi::retain_workspace_panel::<ReviewPanel>(effects);
    let workspaces = cx.observe_new::<Workspace>(|workspace, _, _| {
        workspace.register_action(|workspace, action: &OpenReview, window, cx| {
            let panel = workspace.panel::<ReviewPanel>(cx);
            if let Some(panel) = panel {
                panel.update(cx, |panel, cx| {
                    panel.session_filter = action.session_id.clone();
                    let hunks = panel.hunks(cx);
                    panel.epochs.clear();
                    panel.ensure_epochs(&hunks, cx);
                    panel.select_first_pending(cx);
                });
            }
            workspace.open_panel::<ReviewPanel>(window, cx);
        });
    });
    effects.retain_subscription(workspaces);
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
}

fn reject_groups(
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
async fn reject_layers(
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
}

impl ReviewPanel {
    async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        workspace.update_in(&mut cx, |_, window, cx| {
            let feedback_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Comment on this change", window, cx);
                editor.set_show_gutter(false, cx);
                editor
            });
            let panel = cx.new(|cx| Self {
                workspace: workspace.clone(),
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
            });
            if let Some(tracker) = agent_changes(cx) {
                let weak_panel = panel.downgrade();
                let subscription =
                    cx.subscribe(&tracker, move |_, _, _: &agent_changes::ChangeEvent, cx| {
                        weak_panel.update(cx, |_, cx| cx.notify()).log_err();
                    });
                panel.update(cx, |panel, _| {
                    panel.tracker_subscription = Some(subscription)
                });
            }
            Ok(panel)
        })?
    }

    fn hunks(&self, cx: &App) -> Vec<AgentHunk> {
        let Some(tracker) = agent_changes(cx) else {
            return Vec::new();
        };
        let mut hunks = tracker.read(cx).hunks(HunkFilter::Project, cx);
        if let Some(session_id) = &self.session_filter {
            hunks.retain(|hunk| hunk.session.session_id.as_ref() == session_id);
        }
        hunks.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then_with(|| left.baseline_range.start.cmp(&right.baseline_range.start))
                .then_with(|| left.id.0.cmp(&right.id.0))
        });
        hunks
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

    fn accept_all(&mut self, hunks: &[AgentHunk], cx: &mut App) {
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
                    panel.undo_history.record_all(action_id, decisions)
                }) {
                    log::error!("record reject all undo state failed: {error:#}");
                }
                crate::schedule_editor_notify(cx);
            });
        });
        super::remember_task(follow);
    }

    fn confirm_reject_all(&self, window: &mut Window, cx: &mut Context<Self>) {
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
        let detail = ui_text::text!(
            "This will reject pending changes across {files} files.",
            files = files.len()
        );
        let level = if files.len() > 1 {
            gpui::PromptLevel::Critical
        } else {
            gpui::PromptLevel::Warning
        };
        let answer = window.prompt(
            level,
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
            (None, _) => 0,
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
            .or_else(|| preferred_hunk(&hunks).cloned())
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
        if accept {
            let action_id = self.undo_history.begin_action();
            match tracker.update(cx, |tracker, cx| tracker.accept(epoch, &[hunk.id], cx)) {
                Ok(decision) => self.undo_history.record(action_id, decision),
                Err(error) => log::error!("accept review hunk failed: {error:#}"),
            }
            crate::schedule_editor_notify(cx);
        } else {
            let action_id = self.undo_history.begin_action();
            let task = tracker.update(cx, |tracker, cx| tracker.reject(epoch, &[hunk.id], cx));
            let panel = cx.weak_entity();
            super::watch_reject_with(task, cx, move |decision, cx| {
                panel
                    .update(cx, |panel, _| {
                        panel.undo_history.record(action_id, decision)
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
                    .update(cx, |panel, _| {
                        panel.undo_history.record(action_id, decision)
                    })
                    .log_err();
            });
        }
    }
}

impl EventEmitter<PanelEvent> for ReviewPanel {}

impl Focusable for ReviewPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ReviewPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hunks = self.hunks(cx);
        self.ensure_epochs(&hunks, cx);
        let mut files: BTreeMap<ProjectPath, Vec<AgentHunk>> = BTreeMap::new();
        for hunk in hunks.iter().cloned() {
            files.entry(hunk.path.clone()).or_default().push(hunk);
        }

        let selected_path = self
            .selected_path
            .as_ref()
            .filter(|path| files.contains_key(*path))
            .cloned()
            .or_else(|| preferred_hunk(&hunks).map(|hunk| hunk.path.clone()));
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
            });

        let mut file_list = v_flex()
            .id("review-files")
            .w(px(REVIEW_FILE_COLUMN_WIDTH))
            .h_full()
            .overflow_y_scroll()
            .border_r_1();
        for (path, file_hunks) in &files {
            let selected = selected_path.as_ref() == Some(path);
            let path_for_click = path.clone();
            let first_hunk = preferred_hunk(file_hunks).map(|hunk| hunk.id);
            let count = file_hunks
                .iter()
                .filter(|hunk| is_actionable(&hunk.status))
                .count();
            file_list = file_list.child(
                h_flex()
                    .gap_1()
                    .when(count > 0, |row| {
                        row.child(StatusGlyph::new(StatusGlyphKind::AgentUnreviewed))
                    })
                    .child(
                        Button::new(
                            format!("review-file-{}", path.path.as_ref().as_unix_str()),
                            path.path.as_ref().as_unix_str().to_owned(),
                        )
                        .style(if selected {
                            ButtonStyle::Filled
                        } else {
                            ButtonStyle::Transparent
                        })
                        .size(ButtonSize::Compact)
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_path = Some(path_for_click.clone());
                            this.selected_hunk = first_hunk;
                            cx.notify();
                        })),
                    ),
            );
            if count > 0 {
                file_list = file_list.child(
                    div()
                        .px_2()
                        .text_xs()
                        .text_color(cx.theme().colors().text_muted)
                        .child(format!("{count} pending")),
                );
            }
        }

        let workspace = self.workspace.clone();
        let review_actions = h_flex()
            .gap_1()
            .child(
                Button::new("review-accept-all", "Accept all")
                    .style(ButtonStyle::Secondary)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let hunks = this.hunks(cx);
                        this.accept_all(&hunks, cx);
                    })),
            )
            .child(
                Button::new("review-reject-all", "Reject all…")
                    .style(ButtonStyle::Transparent)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.confirm_reject_all(window, cx);
                    })),
            )
            .child(
                Button::new("review-undo", "Undo last review")
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.undo_review(cx);
                    })),
            );
        let panel_actions = h_flex()
            .gap_1()
            .child(
                Button::new("review-commit", "Commit…")
                    .style(ButtonStyle::PrimaryHuman)
                    .size(ButtonSize::Compact)
                    .on_click(|_, window, cx| {
                        match cx.build_action("git_panel::OpenCommitWithDraft", None) {
                            Ok(action) => window.dispatch_action(action, cx),
                            Err(error) => {
                                log::error!("open commit draft action unavailable: {error:#}")
                            }
                        }
                    }),
            )
            .child(
                Button::new("review-close", "Close review")
                    .size(ButtonSize::Compact)
                    .on_click(move |_, window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.close_panel::<ReviewPanel>(window, cx);
                            })
                            .log_err();
                    }),
            );
        let mut diff_pane = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_2()
            .p_3()
            .child(review_actions)
            .child(panel_actions)
            .when_some(self.batch_error.clone(), |pane, error| {
                pane.child(
                    div()
                        .id("review-error")
                        .role(gpui::Role::Alert)
                        .aria_label(error.clone())
                        .child(Label::new(error).color(Color::Error)),
                )
            });
        if hunks.is_empty() {
            diff_pane = diff_pane.child(div().text_sm().child("No agent changes to review."));
        } else if !hunks.iter().any(|hunk| is_actionable(&hunk.status)) {
            diff_pane = diff_pane.child(div().text_sm().child("Review complete."));
        } else if let Some(hunk) = selected_hunk {
            let title = hunk.path.path.as_ref().as_unix_str().to_owned();
            let status = status_label(&hunk.status);
            let baseline_start = hunk.baseline_range.start.row + 1;
            let baseline_range = if hunk.baseline_range.is_empty() {
                format!("baseline insertion at line {baseline_start}")
            } else {
                format!(
                    "baseline lines {baseline_start}–{}",
                    hunk.baseline_range.end.row
                )
            };
            let details = format!(
                "{} · +{} −{} · {}",
                status, hunk.additions, hunk.deletions, baseline_range
            );
            diff_pane = diff_pane
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(title),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().colors().text_muted)
                        .child(details),
                )
                .child(
                    div()
                        .id("review-why")
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().moon().accent_agent_subtle)
                        .child(Label::new("Why").size(LabelSize::Small))
                        .child(
                            Label::new(if hunk.session.label.is_empty() {
                                hunk.session.provider.to_string().into()
                            } else {
                                hunk.session.label.clone()
                            })
                            .color(Color::Muted),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(
                            Button::new("review-previous", "Previous")
                                .size(ButtonSize::Compact)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.navigate(false, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("review-next", "Next")
                                .size(ButtonSize::Compact)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.navigate(true, cx);
                                    cx.notify();
                                })),
                        ),
                );
            let feedback_hunk = hunk.clone();
            diff_pane = diff_pane.child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        Button::new("review-comment", "Comment")
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.feedback_hunk =
                                    this.selected_actionable_hunk(cx).map(|hunk| hunk.id);
                                window.focus(&this.feedback_editor.focus_handle(cx), cx);
                            })),
                    )
                    .child(self.feedback_editor.clone())
                    .child(
                        Button::new("review-send-feedback", "Send feedback")
                            .style(ButtonStyle::PrimaryAgent)
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.feedback_hunk.is_none() {
                                    this.feedback_hunk = Some(feedback_hunk.id);
                                }
                                this.send_feedback(window, cx);
                            })),
                    ),
            );
            match hunk.status {
                HunkStatus::Pending => {
                    let accept_id = hunk.id;
                    let reject_id = hunk.id;
                    diff_pane = diff_pane.child(
                        div()
                            .flex()
                            .gap_1()
                            .child(
                                Button::new("review-accept", "Accept")
                                    .style(ButtonStyle::PrimaryHuman)
                                    .size(ButtonSize::Compact)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.decide(accept_id, true, cx);
                                    })),
                            )
                            .child(
                                Button::new("review-reject", "Reject")
                                    .style(ButtonStyle::Danger)
                                    .size(ButtonSize::Compact)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.decide(reject_id, false, cx);
                                    })),
                            ),
                    );
                }
                HunkStatus::Conflicted { .. } => {
                    let keep_id = hunk.id;
                    let take_id = hunk.id;
                    diff_pane = diff_pane.child(
                        div()
                            .flex()
                            .gap_1()
                            .child(
                                Button::new("review-keep-mine", "Keep mine")
                                    .size(ButtonSize::Compact)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.resolve(keep_id, Resolution::KeepMine, cx);
                                    })),
                            )
                            .child(
                                Button::new("review-take-agent", "Take agent's")
                                    .size(ButtonSize::Compact)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.resolve(take_id, Resolution::TakeAgent, cx);
                                    })),
                            ),
                    );
                }
                _ => {}
            }
            let diff_text =
                agent_changes(cx).and_then(|tracker| tracker.read(cx).hunk_text(hunk.id, cx));
            let diff_content = match diff_text {
                Some(diff) => h_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .p_2()
                            .rounded_md()
                            .bg(cx.theme().colors().editor_background)
                            .child(
                                div()
                                    .mb_1()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(cx.theme().colors().text_muted)
                                    .child("Before"),
                            )
                            .child(div().text_xs().child(diff.before)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .p_2()
                            .rounded_md()
                            .bg(cx.theme().colors().editor_background)
                            .child(
                                div()
                                    .mb_1()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(cx.theme().colors().text_muted)
                                    .child("After"),
                            )
                            .child(div().text_xs().child(diff.after)),
                    ),
                None => v_flex()
                    .flex_1()
                    .min_h_0()
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().colors().editor_background)
                    .text_xs()
                    .text_color(cx.theme().colors().text_muted)
                    .child("Diff content is unavailable for this hunk."),
            };
            diff_pane = diff_pane.child(diff_content);
        }

        div()
            .id("agent-review")
            .role(gpui::Role::Region)
            .aria_label("Review agent changes")
            .tab_group()
            .flex()
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .key_context("ReviewTab")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &AcceptHunk, _, cx| {
                if let Some(hunk) = this.selected_actionable_hunk(cx) {
                    this.decide(hunk.id, true, cx);
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &RejectHunk, _, cx| {
                if let Some(hunk) = this.selected_actionable_hunk(cx) {
                    this.decide(hunk.id, false, cx);
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &AcceptAll, _, cx| {
                let hunks = this.hunks(cx);
                this.accept_all(&hunks, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &RejectAll, window, cx| {
                this.confirm_reject_all(window, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &NextHunk, _, cx| {
                this.navigate(true, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PrevHunk, _, cx| {
                this.navigate(false, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NextFile, _, cx| {
                this.navigate_file(true, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PrevFile, _, cx| {
                this.navigate_file(false, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &UndoDecision, _, cx| {
                this.undo_review(cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &CommentHunk, window, cx| {
                window.focus(&this.feedback_editor.focus_handle(cx), cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &SendFeedback, window, cx| {
                if this.feedback_hunk.is_none() {
                    this.feedback_hunk = this.selected_actionable_hunk(cx).map(|hunk| hunk.id);
                }
                this.send_feedback(window, cx);
                cx.stop_propagation();
            }))
            .child(file_list)
            .child(diff_pane)
    }
}

impl Panel for ReviewPanel {
    fn persistent_name() -> &'static str {
        "Agent Review"
    }
    fn panel_key() -> &'static str {
        "AgentReviewPanel"
    }
    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Right
    }
    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }
    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}
    fn default_size(&self, _: &Window, _: &App) -> gpui::Pixels {
        px(640.)
    }
    fn min_size(&self, _: &Window, _: &App) -> Option<gpui::Pixels> {
        Some(px(440.))
    }
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        None
    }
    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Review")
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(OpenReview { session_id: None })
    }
    fn activation_priority(&self) -> u32 {
        12
    }
}

fn is_actionable(status: &HunkStatus) -> bool {
    matches!(status, HunkStatus::Pending | HunkStatus::Conflicted { .. })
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

    #[test]
    fn review_file_column_keeps_the_q24_width() {
        assert_eq!(REVIEW_FILE_COLUMN_WIDTH, 220.0);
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
            ReviewPanel {
                workspace: WeakEntity::new_invalid(),
                focus_handle: cx.focus_handle(),
                selected_path: None,
                selected_hunk: None,
                session_filter: None,
                epochs: HashMap::new(),
                undo_history: ReviewUndoHistory::default(),
                batch_running: false,
                batch_error: Some("Review failed".into()),
                feedback_editor,
                feedback_hunk: None,
                tracker_subscription: None,
            }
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
                    "Review agent changes" | "Accept all" | "Reject all…" | "Review failed"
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
                ("Button".into(), "Reject all…".into()),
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
