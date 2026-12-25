use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    time::Instant,
};

use agent_changes::{
    AgentHunk, HunkFilter, HunkId, HunkStatus, Resolution, SessionKey, agent_changes,
};
use editor::hunk_source::{
    AGENT_BACKGROUND_TOKEN, AGENT_HUNK_KEY_CONTEXT, AGENT_RAIL_TOKEN, AgentCursorLabel,
    ExternalHunk, ExternalHunkSource, HunkStyle, accept_fade, cursor_inside, harvest_glow_alpha,
    reject_fade, visible_alpha,
};
use editor::{Editor, EditorMode};
use gpui::PromptButton;
use gpui::{AnyElement, App, Entity, Focusable as _, IntoElement, WeakEntity, Window};
use language::Buffer;
use project::ProjectPath;
use text::Anchor;
use ui::prelude::*;
use util::ResultExt as _;

use crate::{
    Fade, ShownHunk, offer_undo, present_hunk_diff, remember_task, review_panel,
    review_scene::{
        DiffHunkScene, HUNK_RADIUS, HunkHandlers, HunkPhase, HunkSurface, SceneHandler, hunk_header,
    },
    review_state, schedule_editor_notify, watch_reject, watch_resolve,
};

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
    fn agent_cursor(&self, buffer: &Entity<Buffer>, cx: &App) -> Option<AgentCursorLabel> {
        let path = project_path_of(buffer, cx)?;
        let state = review_state()?;
        let write = state.borrow().cursor_writes.get(&path)?.clone();
        if write.at.elapsed() >= editor::hunk_source::AGENT_CURSOR_LIFETIME {
            return None;
        }
        let snapshot = buffer.read(cx).text_snapshot();
        if write.row > snapshot.max_point().row {
            return None;
        }
        let point = text::Point::new(write.row, snapshot.line_len(write.row));
        Some(AgentCursorLabel {
            anchor: snapshot.anchor_before(point),
            name: agent_spi::agent_registry(cx).display_name(&write.session.provider),
            at: write.at,
        })
    }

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
        let token_alpha = cx.theme().moon().accent_agent_glow.a;
        let agent_hunks = tracker.read(cx).hunks(HunkFilter::Path(path.clone()), cx);
        let mut order: Vec<_> = agent_hunks
            .iter()
            .filter(|hunk| !matches!(hunk.status, HunkStatus::Stale | HunkStatus::Rejected))
            .map(|hunk| (hunk.baseline_range.start, hunk.id))
            .collect();
        order.sort_by_key(|(start, id)| (*start, id.0));
        let mut shown = Vec::new();
        let mut painted = Vec::new();
        {
            let mut state = state.borrow_mut();
            for hunk in agent_hunks {
                if hunk.current_range.start.buffer_id != buffer_id {
                    continue;
                }
                if !cursor_inside(&hunk.current_range.start, &range, &text_snapshot)
                    && !cursor_inside(&range.start, &hunk.current_range, &text_snapshot)
                {
                    continue;
                }
                let glow = glow_factor(&hunk, &state.glow_started, now, reduce_motion, token_alpha);
                let Some(style) = style_for(&hunk, glow, reduce_motion, now, &mut state.fades)
                else {
                    continue;
                };
                shown.push(ShownHunk {
                    id: hunk.id,
                    session: hunk.session.clone(),
                    path: path.clone(),
                    range: hunk.current_range.clone(),
                    buffer_id,
                    status: hunk.status.clone(),
                    additions: hunk.additions,
                    deletions: hunk.deletions,
                    ordinal: order
                        .iter()
                        .position(|(_, id)| *id == hunk.id)
                        .map_or(1, |index| index + 1),
                    total: order.len().max(1),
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
            state
                .shown
                .iter()
                .find(|entry| entry.range == hunk.range)
                .cloned()
        }?;
        let phase = match shown.status {
            HunkStatus::Pending => HunkPhase::Pending,
            HunkStatus::Conflicted { .. } => HunkPhase::Conflicted,
            HunkStatus::Accepted
            | HunkStatus::Rejected
            | HunkStatus::Stale
            | HunkStatus::Applying => return None,
        };
        let registry = agent_spi::agent_registry(cx);
        let file_name = shown
            .path
            .path
            .file_name()
            .map(|name| name.to_owned())
            .unwrap_or_else(|| shown.path.path.as_ref().as_unix_str().to_owned());
        let scene = DiffHunkScene {
            id: format!("agent-hunk-{}", shown.id.0).into(),
            agent: registry.display_name(&shown.session.provider),
            agent_icon: Some(registry.icon(&shown.session.provider)),
            show_avatar: true,
            title: hunk_title(&file_name, shown.ordinal, shown.total).into(),
            stats: Some((shown.additions, shown.deletions)),
            lines: Vec::new(),
            phase,
            selected: true,
            reduce_motion: cx.reduce_motion(),
            rejection: None,
            reading: None,
        };
        let handler = |shown: &ShownHunk, action: fn(&ShownHunk, &mut App)| -> SceneHandler {
            let shown = shown.clone();
            Rc::new(move |_window, cx| action(&shown, cx))
        };
        let handlers = HunkHandlers {
            accept: Some(handler(&shown, |shown, cx| {
                decide_one(&shown.session, shown.id, &shown.status, true, cx);
            })),
            reject: Some(handler(&shown, |shown, cx| {
                decide_one(&shown.session, shown.id, &shown.status, false, cx);
            })),
            keep_mine: Some(handler(&shown, |shown, cx| {
                resolve_conflict(&shown.session, shown.id, Resolution::KeepMine, cx);
            })),
            take_agent: Some(handler(&shown, |shown, cx| {
                resolve_conflict(&shown.session, shown.id, Resolution::TakeAgent, cx);
            })),
            select: None,
            open_review: Some({
                let editor = self.editor.clone();
                let shown = shown.clone();
                Rc::new(move |window, cx| open_diff(&editor, &shown, window, cx))
            }),
            undo: None,
            reason_input: None,
        };
        // The editor lays controls out in a 420x32 box pinned to the right of the hunk's first
        // row, so the header floats there as its own rounded surface instead of spanning the
        // text column.
        Some(
            div()
                .rounded(HUNK_RADIUS)
                .overflow_hidden()
                .shadow(ui::ElevationIndex::Surface.shadow(cx))
                .child(hunk_header(&scene, &handlers, HunkSurface::Editor, cx))
                .into_any_element(),
        )
    }
}

/// "client.rs · hunk 1 of 2", as in the DiffHunk card header.
pub(crate) fn hunk_title(file_name: &str, ordinal: usize, total: usize) -> String {
    ui_text::text!(
        "{file} · hunk {ordinal} of {total}",
        file = file_name,
        ordinal = ordinal,
        total = total
    )
    .to_string()
}

fn glow_factor(
    hunk: &AgentHunk,
    started: &HashMap<HunkId, Instant>,
    now: Instant,
    reduce_motion: bool,
    token_alpha: f32,
) -> f32 {
    if !matches!(hunk.status, HunkStatus::Pending) {
        return 0.0;
    }
    let Some(started) = started.get(&hunk.id).copied() else {
        return 0.0;
    };
    harvest_glow_alpha(
        now.saturating_duration_since(started),
        reduce_motion,
        token_alpha,
    )
}

fn style_for(
    hunk: &AgentHunk,
    glow: f32,
    reduce_motion: bool,
    now: Instant,
    fades: &mut HashMap<HunkId, Fade>,
) -> Option<HunkStyle> {
    let (fade, glow) = match hunk.status {
        HunkStatus::Pending | HunkStatus::Conflicted { .. } | HunkStatus::Applying => {
            fades.remove(&hunk.id);
            let glow = if matches!(hunk.status, HunkStatus::Pending) {
                glow
            } else {
                0.0
            };
            (1.0, glow)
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
            (alpha, 0.0)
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

pub(crate) fn project_path_of(buffer: &Entity<Buffer>, cx: &App) -> Option<ProjectPath> {
    let buffer = buffer.read(cx);
    #[cfg(test)]
    if buffer.file().is_none() {
        return Some(ProjectPath::root_path(project::WorktreeId::from_usize(
            buffer.remote_id().to_proto() as usize,
        )));
    }
    let file = buffer.file()?;
    Some(ProjectPath::from_file(file.as_ref(), cx))
}

pub(crate) fn open_diff(
    editor: &WeakEntity<Editor>,
    shown: &ShownHunk,
    window: &mut Window,
    cx: &mut App,
) {
    present_hunk_diff(&shown.session, cx);
    editor
        .update(cx, |editor, cx| {
            editor.select_buffer_range(shown.range.clone(), window, cx);
        })
        .log_err();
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
    // A conflict is never accepted or rejected blindly. Keep mine and Take agent's are the only
    // writes, and they go through `resolve`.
    if !matches!(status, HunkStatus::Pending) {
        return;
    }
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    if accept {
        if let Err(error) = tracker.update(cx, |tracker, cx| {
            let epoch = tracker.inline_epoch(session, cx);
            tracker.accept(epoch, &[id], cx)
        }) {
            log::error!("accept hunk failed: {error:#}");
        }
        schedule_editor_notify(cx);
        return;
    }
    let session = session.clone();
    let task = tracker.update(cx, |tracker, cx| {
        let epoch = tracker.inline_epoch(&session, cx);
        tracker.reject(epoch, &[id], cx)
    });
    watch_reject(task, cx);
}

pub(crate) fn resolve_conflict(session: &SessionKey, id: HunkId, how: Resolution, cx: &mut App) {
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    let session = session.clone();
    let task = tracker.update(cx, |tracker, cx| {
        let epoch = tracker.inline_epoch(&session, cx);
        tracker.resolve(epoch, id, how, cx)
    });
    watch_resolve(task, cx);
}

pub(crate) fn decide_all(hunks: &[AgentHunk], accept: bool, cx: &mut App) {
    if !accept && reject_spans_files(hunks, cx) {
        return;
    }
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
        if accept {
            accept_ids(&session, &ids, cx);
        } else {
            reject_ids(&session, &ids, cx);
        }
    }
}

/// Reject all on a session that still has hunks in more than one file waits for the confirm
/// dialog. Writing the focused file first would reject work before that dialog can open.
pub(crate) fn reject_spans_files(hunks: &[AgentHunk], cx: &App) -> bool {
    let Some(tracker) = agent_changes(cx) else {
        return false;
    };
    let mut sessions = Vec::new();
    for hunk in hunks {
        if !sessions.iter().any(|session| session == &hunk.session) {
            sessions.push(hunk.session.clone());
        }
    }
    for session in sessions {
        let all = tracker.read(cx).hunks(HunkFilter::Session(session), cx);
        let mut paths = HashSet::new();
        for hunk in all {
            if matches!(
                hunk.status,
                HunkStatus::Pending | HunkStatus::Conflicted { .. }
            ) {
                paths.insert(hunk.path);
            }
        }
        if paths.len() > 1 {
            return true;
        }
    }
    false
}

/// Opens the Eclipse confirm dialog for a reject that reaches past the focused file, and rejects
/// every pending hunk of the affected sessions once the person confirms.
pub(crate) fn confirm_reject_all(hunks: &[AgentHunk], window: &mut Window, cx: &mut App) {
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    let mut sessions = Vec::new();
    for hunk in hunks {
        if !sessions.contains(&hunk.session) {
            sessions.push(hunk.session.clone());
        }
    }
    let pending: Vec<AgentHunk> = tracker
        .read(cx)
        .hunks(HunkFilter::PendingOnly, cx)
        .into_iter()
        .filter(|hunk| {
            matches!(hunk.status, HunkStatus::Pending) && sessions.contains(&hunk.session)
        })
        .collect();
    let files = pending
        .iter()
        .map(|hunk| &hunk.path)
        .collect::<HashSet<_>>()
        .len();
    if files == 0 {
        return;
    }
    let detail = ui_text::text!(
        "This will reject pending changes across {files} files.",
        files = files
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
    let task = cx.spawn(async move |cx| match answer.await {
        Ok(0) => {
            let epochs: HashMap<_, _> = tracker.update(cx, |tracker, cx| {
                sessions
                    .iter()
                    .map(|session| (session.clone(), tracker.inline_epoch(session, cx)))
                    .collect()
            });
            let groups = review_panel::reject_groups(&pending, pending.clone(), &epochs);
            let (decisions, error) = review_panel::reject_layers(&tracker, groups, cx).await;
            cx.update(|cx| {
                if let Some(&decision) = decisions.last() {
                    offer_undo(decision, cx);
                }
                if let Some(error) = error {
                    log::error!("reject all agent hunks failed: {error}");
                }
                schedule_editor_notify(cx);
            });
        }
        Ok(_) => {}
        Err(error) => log::error!("reject all confirmation failed: {error:#}"),
    });
    remember_task(task);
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
    schedule_editor_notify(cx);
}

fn reject_ids(session: &SessionKey, ids: &[HunkId], cx: &mut App) {
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    let session = session.clone();
    let task = tracker.update(cx, |tracker, cx| {
        let epoch = tracker.inline_epoch(&session, cx);
        tracker.reject(epoch, ids, cx)
    });
    watch_reject(task, cx);
}

pub(crate) fn select_adjacent(
    editor: &mut Editor,
    forward: bool,
    window: &mut Window,
    cx: &mut gpui::Context<Editor>,
) {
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
