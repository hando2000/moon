use std::path::PathBuf;

use agent_changes::{
    AgentHunk, ChangeEvent, CheckRun, HunkFilter, SessionKey, TurnAccount, TurnId, TurnSummary,
    agent_changes, session_conversations,
};
use gpui::{App, Context, SharedString, Task, Window};
use util::ResultExt as _;

use super::{ReviewPanel, is_actionable};
use crate::{
    review_scene::{ReviewTurnRow, ReviewTurns},
    rewind_dialog::{RewindDialog, RewindRequest},
};

/// The turns of the session in review.
#[derive(Default)]
pub(super) struct TurnReview {
    pub(super) session: Option<SessionKey>,
    pub(super) turns: Vec<TurnSummary>,
    /// Why there are no turns to show.
    notice: Option<SharedString>,
    /// Only this turn's changes are shown, or every turn's with `None`.
    pub(super) selected: Option<TurnId>,
    account: Option<(TurnId, TurnAccount)>,
    loading: Option<Task<()>>,
    account_loading: Option<Task<()>>,
}

impl TurnReview {
    pub(super) fn selected_turn(&self) -> Option<&TurnSummary> {
        let id = self.selected?;
        self.turns.iter().find(|turn| turn.turn_id == id)
    }

    /// The turn that the Why block and the rewind button are about.
    pub(super) fn turn_in_focus(&self) -> Option<&TurnSummary> {
        self.selected_turn()
            .or_else(|| self.turns.iter().rev().find(|turn| turn.files > 0))
            .or_else(|| self.turns.last())
    }

    fn account_in_focus(&self) -> Option<&TurnAccount> {
        let turn = self.turn_in_focus()?;
        self.account
            .as_ref()
            .filter(|(id, _)| *id == turn.turn_id)
            .map(|(_, account)| account)
    }

    pub(super) fn why(&self) -> Option<SharedString> {
        self.account_in_focus()?.why.clone()
    }

    pub(super) fn check(&self) -> Option<SharedString> {
        let turn = self.turn_in_focus()?;
        let account = self.account_in_focus();
        let checks = account.map_or(&[][..], |account| account.checks.as_slice());
        check_line(checks, turn.check_passed)
            .or_else(|| account.map(|_| ui_text::text!("Moon saw no check run in this turn.")))
    }

    pub(super) fn check_note(&self) -> Option<SharedString> {
        let turn = self.turn_in_focus()?;
        let passed = self
            .account_in_focus()
            .and_then(|account| account.checks.last())
            .map(|check| check.passed)
            .or(turn.check_passed)?;
        Some(if passed {
            ui_text::text!("checks passed")
        } else {
            ui_text::text!("checks failed")
        })
    }
}

fn ordinal(number: usize) -> Option<SharedString> {
    Some(match number {
        2 => ui_text::text!("second"),
        3 => ui_text::text!("third"),
        4 => ui_text::text!("fourth"),
        5 => ui_text::text!("fifth"),
        _ => return None,
    })
}

/// Says how the last check of a turn went, and how many attempts it took to pass.
pub(super) fn check_line(checks: &[CheckRun], measured: Option<bool>) -> Option<SharedString> {
    let Some(last) = checks.last() else {
        return Some(if measured? {
            ui_text::text!("✓ The checks passed.")
        } else {
            ui_text::text!("✕ The last check failed.")
        });
    };
    if !last.passed {
        return Some(match &last.error_code {
            Some(code) => ui_text::text!(
                "✕ {command} failed with {code}.",
                command = last.command,
                code = code
            ),
            None => ui_text::text!("✕ {command} failed.", command = last.command),
        });
    }
    let failures: Vec<_> = checks
        .iter()
        .rev()
        .skip(1)
        .filter(|check| check.command == last.command)
        .take_while(|check| !check.passed)
        .collect();
    let Some(first) = failures.last() else {
        return Some(ui_text::text!(
            "✓ {command} passed.",
            command = last.command
        ));
    };
    let attempts = failures.len() + 1;
    let passed = match ordinal(attempts) {
        Some(attempt) => ui_text::text!(
            "✓ {command} passed on the {attempt} attempt.",
            command = last.command,
            attempt = attempt
        ),
        None => ui_text::text!(
            "✓ {command} passed after {attempts} attempts.",
            command = last.command,
            attempts = attempts
        ),
    };
    let failed = match &first.error_code {
        Some(code) => ui_text::text!(
            "The first failed with {code} and the agent fixed it.",
            code = code
        ),
        None => ui_text::text!("The first failed and the agent fixed it."),
    };
    Some(format!("{passed} {failed}").into())
}

impl ReviewPanel {
    /// What the tab shows: the changes of the selected turn, or of the whole session.
    pub(super) fn hunks(&self, cx: &App) -> Vec<AgentHunk> {
        self.filtered_hunks(self.turns.selected.map(HunkFilter::Turn), cx)
    }

    pub(super) fn session_hunks(&self, cx: &App) -> Vec<AgentHunk> {
        self.filtered_hunks(None, cx)
    }

    fn filtered_hunks(&self, filter: Option<HunkFilter>, cx: &App) -> Vec<AgentHunk> {
        let Some(tracker) = agent_changes(cx) else {
            return Vec::new();
        };
        let mut hunks = tracker
            .read(cx)
            .hunks(filter.unwrap_or(HunkFilter::Project), cx);
        if let Some(session_id) = &self.session_filter {
            hunks.retain(|hunk| hunk.session.session_id.as_ref() == session_id);
        }
        hunks.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then_with(|| left.baseline_range.start.cmp(&right.baseline_range.start))
                .then_with(|| left.id.0.cmp(&right.id.0))
        });
        self.sort_for_reading(&mut hunks, cx);
        hunks
    }

    pub(super) fn project_roots(&self, cx: &App) -> Vec<PathBuf> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Vec::new();
        };
        workspace
            .read(cx)
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .collect()
    }

    /// The session of the change in front. With nothing left to review it stays the last one, so
    /// that its turns can still be rewound.
    fn session_in_review(&self, cx: &App) -> Option<SessionKey> {
        let known = self.turns.session.as_ref().filter(|session| {
            self.session_filter
                .as_deref()
                .is_none_or(|id| session.session_id.as_ref() == id)
        });
        if self.turns.selected.is_some()
            && let Some(known) = known
        {
            return Some(known.clone());
        }
        let hunks = self.session_hunks(cx);
        let in_front = self
            .selected_hunk
            .and_then(|id| hunks.iter().find(|hunk| hunk.id == id))
            .or_else(|| hunks.iter().find(|hunk| is_actionable(&hunk.status)))
            .or_else(|| hunks.first())
            .map(|hunk| hunk.session.clone());
        in_front.or_else(|| known.cloned()).or_else(|| {
            session_conversations(cx)?.find_session(
                self.session_filter.as_deref(),
                &self.project_roots(cx),
                cx,
            )
        })
    }

    pub(super) fn follow_session(&mut self, cx: &mut Context<Self>) {
        if self.session_in_review(cx) != self.turns.session {
            self.refresh_turns(cx);
        }
    }

    pub(super) fn tracker_changed(&mut self, event: &ChangeEvent, cx: &mut Context<Self>) {
        self.drop_restored_rejections(cx);
        self.check_completion(cx);
        if let ChangeEvent::TurnsChanged { session } | ChangeEvent::SessionSummary { session, .. } =
            event
            && self
                .turns
                .session
                .as_ref()
                .is_none_or(|known| known == session)
        {
            self.refresh_turns(cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_turns(&mut self, cx: &mut Context<Self>) {
        let session = self.session_in_review(cx);
        if session != self.turns.session {
            self.turns = TurnReview {
                session: session.clone(),
                ..TurnReview::default()
            };
        }
        let (Some(session), Some(tracker)) = (session, agent_changes(cx)) else {
            return;
        };
        if let Some(reason) = tracker.read(cx).checkpoints_unavailable(cx) {
            self.turns.turns.clear();
            self.turns.selected = None;
            self.turns.notice = Some(ui_text::text!(
                "Checkpoints are off, so turns can't be rewound: {reason}",
                reason = reason
            ));
            return;
        }
        let load = tracker.read(cx).turns(&session, cx);
        self.turns.loading = Some(cx.spawn(async move |panel, cx| {
            let turns = load.await;
            panel
                .update(cx, |panel, cx| {
                    match turns {
                        Ok(turns) => {
                            panel.turns.notice = turns
                                .is_empty()
                                .then(|| ui_text::text!("Moon recorded no turns for this chat."));
                            panel.turns.turns = turns;
                        }
                        Err(error) => {
                            log::error!("could not load the turns of a session: {error:#}");
                            panel.turns.notice = Some(ui_text::text!(
                                "Moon couldn't load the turns: {error}",
                                error = format!("{error:#}")
                            ));
                        }
                    }
                    if panel.turns.selected_turn().is_none() {
                        panel.turns.selected = None;
                    }
                    panel.refresh_account(cx);
                    cx.notify();
                })
                .log_err();
        }));
    }

    fn refresh_account(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(turn), Some(conversations)) = (
            self.turns.session.clone(),
            self.turns.turn_in_focus().cloned(),
            session_conversations(cx),
        ) else {
            self.turns.account = None;
            return;
        };
        let later: Vec<_> = self
            .turns
            .turns
            .iter()
            .filter(|later| later.turn_no > turn.turn_no)
            .cloned()
            .collect();
        let account = conversations.turn_account(&session, &turn, &later, cx);
        self.turns.account_loading = Some(cx.spawn(async move |panel, cx| {
            let account = account.await;
            panel
                .update(cx, |panel, cx| {
                    panel.turns.account = account.map(|account| (turn.turn_id, account));
                    cx.notify();
                })
                .log_err();
        }));
    }

    pub(super) fn select_turn(&mut self, turn: Option<TurnId>, cx: &mut Context<Self>) {
        self.turns.selected = turn;
        self.select_first_pending(cx);
        self.refresh_account(cx);
        cx.notify();
    }

    /// Every turn together comes after the last one.
    pub(super) fn move_turn(&mut self, next: bool, cx: &mut Context<Self>) {
        let turns = &self.turns.turns;
        let current = self
            .turns
            .selected
            .and_then(|id| turns.iter().position(|turn| turn.turn_id == id))
            .unwrap_or(turns.len());
        let target = if next {
            current.saturating_add(1)
        } else {
            current.saturating_sub(1)
        };
        let target = turns.get(target).map(|turn| turn.turn_id);
        self.select_turn(target, cx);
    }

    pub(super) fn turns_scene(&self) -> Option<ReviewTurns> {
        let session = self.turns.session.as_ref()?;
        Some(ReviewTurns {
            rows: self
                .turns
                .turns
                .iter()
                .map(|turn| ReviewTurnRow {
                    number: turn.turn_no,
                    title: turn.prompt.as_ref().map_or_else(
                        || ui_text::text!("Turn {number}", number = turn.turn_no),
                        |prompt| prompt.title.clone().into(),
                    ),
                    additions: turn.additions,
                    deletions: turn.deletions,
                    checkpointed: turn.checkpointed,
                    selected: self.turns.selected == Some(turn.turn_id),
                })
                .collect(),
            notice: self.turns.notice.clone(),
            rewind_to: self.turns.turn_in_focus().map(|turn| turn.turn_no),
            undo_rewind_to: crate::rewind_dialog::undoable_rewind(session),
        })
    }

    pub(super) fn open_rewind_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(session), Some(turn)) = (
            self.turns.session.clone(),
            self.turns.turn_in_focus().cloned(),
        ) else {
            return;
        };
        let request = RewindRequest {
            session,
            turn_numbers: self
                .turns
                .turns
                .iter()
                .map(|other| other.turn_no)
                .filter(|number| *number >= turn.turn_no)
                .collect(),
            turn,
            roots: self.project_roots(cx),
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.toggle_modal(window, cx, |_, cx| RewindDialog::new(request, cx));
                })
                .log_err();
        });
    }
}

/// Where the changed text starts in a file: the row, and what it says. `near` tells apart several
/// places with the same text.
pub(crate) fn changed_row(file: &str, changed: &str, near: u32) -> Option<(u32, String)> {
    let lines: Vec<&str> = file.lines().collect();
    let changed: Vec<&str> = changed.lines().collect();
    let near = near as usize;
    let Some(offset) = changed.iter().position(|line| !line.trim().is_empty()) else {
        let row = near.min(lines.len().checked_sub(1)?);
        return Some((u32::try_from(row).ok()?, (*lines.get(row)?).to_owned()));
    };
    let start = lines
        .windows(changed.len())
        .enumerate()
        .filter(|(_, window)| *window == changed.as_slice())
        .map(|(row, _)| row)
        .min_by_key(|row| row.abs_diff(near))?;
    let row = start + offset;
    Some((u32::try_from(row).ok()?, (*lines.get(row)?).to_owned()))
}

/// `impl Provider::stream` as a heading: "fn stream", with the keyword the code itself uses.
pub(super) fn symbol_heading(name: &str, lines: &[String]) -> SharedString {
    const KEYWORDS: [&str; 13] = [
        "fn",
        "struct",
        "enum",
        "trait",
        "mod",
        "const",
        "static",
        "type",
        "class",
        "def",
        "function",
        "interface",
        "func",
    ];
    let own_name = name.rsplit("::").next().unwrap_or(name);
    let is_name = |character: char| character.is_alphanumeric() || character == '_';
    let keyword = lines.iter().find_map(|line| {
        let words: Vec<&str> = line
            .split(|character: char| !is_name(character))
            .filter(|word| !word.is_empty())
            .collect();
        words.windows(2).find_map(|pair| match pair {
            [keyword, word] if *word == own_name => {
                KEYWORDS.iter().find(|known| *known == keyword).copied()
            }
            _ => None,
        })
    });
    match keyword {
        Some(keyword) => format!("{keyword} {own_name}").into(),
        None => own_name.to_owned().into(),
    }
}
