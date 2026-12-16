use std::{ops::Range, rc::Rc, time::Instant};

use agent_changes::{
    AgentHunk, HunkFilter, HunkId, HunkStatus, Resolution, SessionKey, agent_changes,
};
use editor::hunk_source::{
    AGENT_BACKGROUND_TOKEN, AGENT_HUNK_KEY_CONTEXT, AGENT_RAIL_TOKEN, ExternalHunk,
    ExternalHunkSource, HunkStyle, accept_fade, cursor_inside, reject_fade, visible_alpha,
};
use editor::{Editor, EditorMode};
use gpui::{
    AnyElement, App, Entity, Focusable as _, IntoElement, Task, TaskExt as _, WeakEntity, Window,
};
use language::Buffer;
use project::ProjectPath;
use text::Anchor;
use ui::{Button, ButtonSize, ButtonStyle, prelude::*};
use util::ResultExt as _;

use crate::{Fade, ShownHunk, review_state, schedule_editor_notify};

pub(crate) struct AgentHunkSource {
    editor: WeakEntity<Editor>,
}

pub(crate) fn install_editor(editor: &mut Editor, cx: &mut gpui::Context<Editor>) {
    if editor.mode().is_single_line() || matches!(editor.mode(), EditorMode::Minimap { .. }) {
        return;
    }
    let Some(state) = review_state() else {
        return;
    };
    let source = Rc::new(AgentHunkSource {
        editor: cx.weak_entity(),
    });
    let subscription = editor.add_external_hunk_source(source, cx);
    let mut state = state.borrow_mut();
    state.editors.push(cx.weak_entity());
    state.installs.push(subscription);
}

impl ExternalHunkSource for AgentHunkSource {
    fn hunks_in(
        &self,
        buffer: &Entity<Buffer>,
        range: Range<Anchor>,
        cx: &App,
    ) -> Vec<ExternalHunk> {
        let Some(state) = review_state() else {
            return Vec::new();
        };
        let Some(path) = project_path_of(buffer, cx) else {
            return Vec::new();
        };
        let Some(tracker) = agent_changes(cx) else {
            return Vec::new();
        };
        let buffer_id = buffer.read(cx).remote_id();
        let text_snapshot = buffer.read(cx).text_snapshot();
        let reduce_motion = cx.reduce_motion();
        let now = Instant::now();
        let agent_hunks = tracker.read(cx).hunks(HunkFilter::Path(path.clone()), cx);
        let mut shown = Vec::new();
        let mut painted = Vec::new();
        {
            let mut state = state.borrow_mut();
            state.glow_until.retain(|_, until| *until > now);
            let glowing = state.glow_until.contains_key(&path);
            for hunk in agent_hunks {
                if hunk.current_range.start.buffer_id != buffer_id {
                    continue;
                }
                if !cursor_inside(&hunk.current_range.start, &range, &text_snapshot)
                    && !cursor_inside(&range.start, &hunk.current_range, &text_snapshot)
                {
                    continue;
                }
                let Some(style) = style_for(&hunk, glowing, reduce_motion, now, &mut state.fades)
                else {
                    continue;
                };
                shown.push(ShownHunk {
                    id: hunk.id,
                    session: hunk.session.clone(),
                    range: hunk.current_range.clone(),
                    buffer_id,
                    status: hunk.status.clone(),
                });
                painted.push(ExternalHunk {
                    range: hunk.current_range,
                    style,
                    key_context: if matches!(
                        hunk.status,
                        HunkStatus::Pending | HunkStatus::Conflicted { .. }
                    ) {
                        AGENT_HUNK_KEY_CONTEXT
                    } else {
                        ""
                    },
                });
            }
            state.shown.retain(|entry| entry.buffer_id != buffer_id);
            state.shown.extend(shown);
            note_presented(&mut state, &path);
        }
        painted
    }

    fn render_controls(
        &self,
        hunk: &ExternalHunk,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let shown = {
            let state = review_state()?;
            let state = state.borrow();
            state.shown.iter().find(|entry| entry.range == hunk.range).cloned()
        }?;
        if !matches!(
            shown.status,
            HunkStatus::Pending | HunkStatus::Conflicted { .. }
        ) {
            return None;
        }
        let accept_session = shown.session.clone();
        let accept_id = shown.id;
        let accept_status = shown.status.clone();
        let reject_session = shown.session.clone();
        let reject_id = shown.id;
        let reject_status = shown.status.clone();
        let editor = self.editor.clone();
        let diff_range = shown.range;
        let border = cx.theme().moon().accent_agent;
        Some(
            h_flex()
                .gap_1()
                .px_1()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(cx.theme().colors().editor_background)
                .child(
                    Button::new(format!("agent-accept-{}", shown.id.0), "Accept ⌘Y")
                        .style(ButtonStyle::PrimaryHuman)
                        .size(ButtonSize::Compact)
                        .on_click(move |_event, _window, cx| {
                            decide_one(&accept_session, accept_id, &accept_status, true, cx);
                        }),
                )
                .child(
                    Button::new(format!("agent-reject-{}", shown.id.0), "Reject ⌘⇧⌫")
                        .style(ButtonStyle::Danger)
                        .size(ButtonSize::Compact)
                        .on_click(move |_event, _window, cx| {
                            decide_one(&reject_session, reject_id, &reject_status, false, cx);
                        }),
                )
                .child(
                    Button::new(format!("agent-diff-{}", shown.id.0), "Diff")
                        .style(ButtonStyle::Secondary)
                        .size(ButtonSize::Compact)
                        .on_click(move |_event, window, cx| {
                            editor
                                .update(cx, |editor, cx| {
                                    editor.select_buffer_range(diff_range.clone(), window, cx);
                                })
                                .log_err();
                        }),
                )
                .into_any_element(),
        )
    }
}

fn style_for(
    hunk: &AgentHunk,
    glowing: bool,
    reduce_motion: bool,
    now: Instant,
    fades: &mut std::collections::HashMap<HunkId, Fade>,
) -> Option<HunkStyle> {
    let (fade, glow) = match hunk.status {
        HunkStatus::Pending | HunkStatus::Conflicted { .. } | HunkStatus::Applying => {
            fades.remove(&hunk.id);
            (1.0, glowing && matches!(hunk.status, HunkStatus::Pending))
        }
        HunkStatus::Accepted | HunkStatus::Rejected => {
            let duration = match hunk.status {
                HunkStatus::Accepted => accept_fade(reduce_motion),
                _ => reject_fade(reduce_motion),
            };
            let (started_at, fade_duration) = {
                let fade = fades.entry(hunk.id).or_insert(Fade {
                    started: now,
                    duration,
                });
                (fade.started, fade.duration)
            };
            let alpha = visible_alpha(
                now.saturating_duration_since(started_at),
                fade_duration,
                reduce_motion,
            );
            if alpha <= 0.0 {
                fades.remove(&hunk.id);
                return None;
            }
            (alpha, false)
        }
        HunkStatus::Stale => return None,
    };
    Some(HunkStyle {
        rail_color_token: AGENT_RAIL_TOKEN.into(),
        background_color_token: AGENT_BACKGROUND_TOKEN.into(),
        fade,
        glow,
    })
}

fn note_presented(state: &mut crate::ReviewState, path: &ProjectPath) {
    let Some(at) = state.pending_latency.remove(path) else {
        return;
    };
    let duration = at.elapsed();
    #[cfg(test)]
    state.samples.push(duration);
    moon_metrics::record_latency(crate::HUNK_LATENCY_SPAN, duration, &[]);
}

fn project_path_of(buffer: &Entity<Buffer>, cx: &App) -> Option<ProjectPath> {
    let buffer = buffer.read(cx);
    let file = buffer.file()?;
    Some(ProjectPath::from_file(file.as_ref(), cx))
}

pub(crate) fn focused_editor(window: &Window, cx: &App) -> Option<Entity<Editor>> {
    let state = review_state()?;
    let editors = state.borrow().editors.clone();
    editors.into_iter().find_map(|editor| {
        let editor = editor.upgrade()?;
        editor.focus_handle(cx).is_focused(window).then_some(editor)
    })
}

pub(crate) fn with_focused_editor(
    cx: &mut App,
    f: impl FnOnce(Entity<Editor>, &mut Window, &mut App),
) {
    let Some(window) = cx.active_window() else {
        return;
    };
    if let Err(error) = window.update(cx, |_view, window, cx| {
        let Some(editor) = focused_editor(window, cx) else {
            return;
        };
        f(editor, window, cx);
    }) {
        log::error!("agent hunk action failed: {error:#}");
    }
}

pub(crate) fn hunk_at_cursor(editor: &Editor, cx: &App) -> Option<AgentHunk> {
    let cursor = editor.anchor_at_cursor(cx)?;
    let buffer = editor.buffer().read(cx).buffer(cursor.buffer_id)?;
    let snapshot = buffer.read(cx).text_snapshot();
    hunks_for(editor, cx).into_iter().find(|hunk| {
        actionable(&hunk.status) && cursor_inside(&cursor, &hunk.current_range, &snapshot)
    })
}

pub(crate) fn pending_in_active_buffer(editor: &Editor, cx: &App) -> Vec<AgentHunk> {
    hunks_for(editor, cx)
        .into_iter()
        .filter(|hunk| actionable(&hunk.status))
        .collect()
}

fn hunks_for(editor: &Editor, cx: &App) -> Vec<AgentHunk> {
    let Some(buffer) = editor.active_buffer(cx) else {
        return Vec::new();
    };
    let Some(path) = project_path_of(&buffer, cx) else {
        return Vec::new();
    };
    let Some(tracker) = agent_changes(cx) else {
        return Vec::new();
    };
    tracker.read(cx).hunks(HunkFilter::Path(path), cx)
}

fn actionable(status: &HunkStatus) -> bool {
    matches!(status, HunkStatus::Pending | HunkStatus::Conflicted { .. })
}

pub(crate) fn decide_one(
    session: &SessionKey,
    id: HunkId,
    status: &HunkStatus,
    accept: bool,
    cx: &mut App,
) {
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    let task = tracker.update(cx, |tracker, cx| {
        let epoch = tracker.inline_epoch(session, cx);
        match (accept, status) {
            (true, HunkStatus::Conflicted { .. }) => {
                tracker.resolve(epoch, id, Resolution::TakeAgent, cx)
            }
            (false, HunkStatus::Conflicted { .. }) => {
                tracker.resolve(epoch, id, Resolution::RestoreBaseline, cx)
            }
            (true, _) => Task::ready(tracker.accept(epoch, &[id], cx)),
            (false, _) => tracker.reject(epoch, &[id], cx),
        }
    });
    task.detach_and_log_err(cx);
    schedule_editor_notify(cx);
}

pub(crate) fn decide_all(hunks: &[AgentHunk], accept: bool, cx: &mut App) {
    let mut grouped: Vec<(SessionKey, Vec<HunkId>, bool)> = Vec::new();
    for hunk in hunks {
        let conflicted = matches!(hunk.status, HunkStatus::Conflicted { .. });
        if let Some((_, ids, _)) = grouped.iter_mut().find(|(session, _, group_conflicted)| {
            session == &hunk.session && *group_conflicted == conflicted
        }) {
            ids.push(hunk.id);
        } else {
            grouped.push((hunk.session.clone(), vec![hunk.id], conflicted));
        }
    }
    for (session, ids, conflicted) in grouped {
        if conflicted {
            for id in ids {
                decide_one(
                    &session,
                    id,
                    &HunkStatus::Conflicted {
                        by: agent_changes::ConflictSource::Human,
                    },
                    accept,
                    cx,
                );
            }
        } else if accept {
            accept_ids(&session, &ids, cx);
        } else {
            reject_ids(&session, &ids, cx);
        }
    }
}

fn accept_ids(session: &SessionKey, ids: &[HunkId], cx: &mut App) {
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    if let Err(error) = tracker.update(cx, |tracker, cx| {
        let epoch = tracker.inline_epoch(session, cx);
        tracker.accept(epoch, ids, cx)
    }) {
        log::error!("accept hunks failed: {error:#}");
    }
}

fn reject_ids(session: &SessionKey, ids: &[HunkId], cx: &mut App) {
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    let task = tracker.update(cx, |tracker, cx| {
        let epoch = tracker.inline_epoch(session, cx);
        tracker.reject(epoch, ids, cx)
    });
    task.detach_and_log_err(cx);
}

pub(crate) fn select_adjacent(editor: &mut Editor, forward: bool, window: &mut Window, cx: &mut gpui::Context<Editor>) {
    let Some(cursor) = editor.anchor_at_cursor(cx) else {
        return;
    };
    let Some(buffer) = editor.buffer().read(cx).buffer(cursor.buffer_id) else {
        return;
    };
    let snapshot = buffer.read(cx).text_snapshot();
    let mut hunks: Vec<_> = pending_in_active_buffer(editor, cx)
        .into_iter()
        .filter(|hunk| hunk.current_range.start.buffer_id == cursor.buffer_id)
        .collect();
    hunks.sort_by(|left, right| {
        left.current_range
            .start
            .cmp(&right.current_range.start, &snapshot)
    });
    let position = hunks.iter().position(|hunk| {
        cursor_inside(&cursor, &hunk.current_range, &snapshot)
            || cursor.cmp(&hunk.current_range.start, &snapshot).is_lt()
    });
    let target = if forward {
        match position {
            Some(index) if cursor_inside(&cursor, &hunks[index].current_range, &snapshot) => {
                index + 1
            }
            Some(index) => index,
            None => return,
        }
    } else {
        match position {
            Some(0) => return,
            Some(index) => index - 1,
            None => hunks.len().saturating_sub(1),
        }
    };
    let Some(hunk) = hunks.get(target) else {
        return;
    };
    editor.select_buffer_range(hunk.current_range.clone(), window, cx);
}
