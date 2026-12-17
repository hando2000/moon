use std::collections::{BTreeMap, HashMap};

use agent_changes::{
    AgentHunk, ConflictSource, HunkFilter, HunkId, HunkStatus, Resolution, ReviewEpoch, SessionKey,
    agent_changes,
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
use ui::{Button, ButtonSize, ButtonStyle, IconName, prelude::*};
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

pub(crate) struct ReviewPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    selected_path: Option<ProjectPath>,
    selected_hunk: Option<HunkId>,
    session_filter: Option<String>,
    epochs: HashMap<SessionKey, ReviewEpoch>,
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
                feedback_editor,
                feedback_hunk: None,
                tracker_subscription: None,
            });
            if let Some(tracker) = agent_changes(cx) {
                let weak_panel = panel.downgrade();
                let subscription = cx.subscribe(&tracker, move |_, _, _, cx| {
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
        for (session, ids) in grouped {
            let Some(epoch) = self.epochs.get(&session).copied() else {
                continue;
            };
            if let Err(error) = tracker.update(cx, |tracker, cx| tracker.accept(epoch, &ids, cx)) {
                log::error!("accept all review hunks failed: {error:#}");
            }
        }
        crate::schedule_editor_notify(cx);
    }

    fn reject_all(&mut self, hunks: &[AgentHunk], cx: &mut App) {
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

        for (session, ids) in grouped {
            let Some(epoch) = self.epochs.get(&session).copied() else {
                continue;
            };
            let task = tracker.update(cx, |tracker, cx| tracker.reject(epoch, &ids, cx));
            super::watch_reject(task, cx);
        }
    }

    fn confirm_reject_all(&self, window: &mut Window, cx: &mut Context<Self>) {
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
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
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
                    let hunks = panel.hunks(cx);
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

    fn undo_review(&self, cx: &mut App) {
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        for epoch in self.epochs.values().copied() {
            let task = tracker.update(cx, |tracker, cx| tracker.undo_last(epoch, cx));
            let follow = cx.spawn(async move |cx| {
                if let Err(error) = task.await {
                    log::error!("undo review decision failed: {error:#}");
                }
                cx.update(|cx| crate::schedule_editor_notify(cx));
            });
            super::remember_task(follow);
        }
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

    fn decide(&mut self, id: HunkId, accept: bool, cx: &mut App) {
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
            if let Err(error) =
                tracker.update(cx, |tracker, cx| tracker.accept(epoch, &[hunk.id], cx))
            {
                log::error!("accept review hunk failed: {error:#}");
            }
            crate::schedule_editor_notify(cx);
        } else {
            let task = tracker.update(cx, |tracker, cx| tracker.reject(epoch, &[hunk.id], cx));
            super::watch_reject(task, cx);
        }
    }

    fn resolve(&self, id: HunkId, resolution: Resolution, cx: &mut App) {
        let Some(hunk) = self.hunks(cx).into_iter().find(|hunk| hunk.id == id) else {
            return;
        };
        if matches!(hunk.status, HunkStatus::Conflicted { .. })
            && let Some(epoch) = self.epochs.get(&hunk.session).copied()
            && let Some(tracker) = agent_changes(cx)
        {
            let task = tracker.update(cx, |tracker, cx| {
                tracker.resolve(epoch, hunk.id, resolution, cx)
            });
            super::watch_resolve(task, cx);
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
            .w(px(220.))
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
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let hunks = this.hunks(cx);
                        this.accept_all(&hunks, cx);
                    })),
            )
            .child(
                Button::new("review-reject-all", "Reject all…")
                    .style(ButtonStyle::Danger)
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
                    .style(ButtonStyle::Primary)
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
            .child(panel_actions);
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
                            .style(ButtonStyle::Primary)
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
}
