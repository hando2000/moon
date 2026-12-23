use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Instant,
};

use agent_changes::{
    ChangeEvent, DecisionId, KeptReason, NotCapturedReason, RewindAction, RewindFile, RewindPlan,
    SessionKey, TurnSummary, agent_changes, session_conversations,
};
use anyhow::{Context as _, Result};
use gpui::{
    AnyElement, App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, MouseButton, Role, SharedString, Task, Window, px,
};
use smallvec::smallvec;
use ui::{Button, ButtonSize, ButtonStyle, Kbd, ModalSize, ModalVariant, MoonDialog, prelude::*};
use ui_text::text;
use util::ResultExt as _;
use workspace::{ModalView, dialog::sample_dialog_scrim_opacity};
use workspace_spi::{Notice, NoticeAction, NoticeActionStyle, NoticeId, NoticeKind, NoticeSource};

use crate::{UndoRewind, review_state};

pub(crate) struct RewindRequest {
    pub(crate) session: SessionKey,
    /// The first turn to undo.
    pub(crate) turn: TurnSummary,
    /// Every turn to undo, oldest first.
    pub(crate) turn_numbers: Vec<u32>,
    pub(crate) roots: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RewindMode {
    CodeAndConversation,
    CodeOnly,
    ConversationOnly,
}

impl RewindMode {
    const ALL: [Self; 3] = [
        Self::CodeAndConversation,
        Self::CodeOnly,
        Self::ConversationOnly,
    ];

    fn includes_code(self) -> bool {
        self != Self::ConversationOnly
    }

    fn includes_conversation(self) -> bool {
        self != Self::CodeOnly
    }
}

/// What the dialog knows about one half of a rewind.
enum Half<T> {
    Checking,
    Ready(T),
    Unavailable(SharedString),
}

impl<T> Half<T> {
    fn blocked(&self) -> Option<SharedString> {
        match self {
            Self::Checking => Some(text!("Checking what can go back…")),
            Self::Ready(_) => None,
            Self::Unavailable(reason) => Some(reason.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DialogButton {
    Cancel,
    Rewind,
}

pub(crate) struct RewindDialog {
    request: Rc<RewindRequest>,
    plan: Option<RewindPlan>,
    code: Half<()>,
    conversation: Half<()>,
    /// `None` until the person chooses, which leaves the first mode that works.
    chosen: Option<RewindMode>,
    button: DialogButton,
    running: bool,
    error: Option<SharedString>,
    focus_handle: FocusHandle,
    opened_at: Instant,
    checking: Option<Task<()>>,
}

/// The rewind that can still be undone, from its toast or the Turns list.
pub(crate) struct LastRewind {
    session: SessionKey,
    to_before_turn: u32,
    decision: Option<DecisionId>,
    conversation: bool,
    pub(crate) notice: NoticeId,
}

pub(crate) fn undoable_rewind(session: &SessionKey) -> Option<u32> {
    let state = review_state()?;
    let state = state.borrow();
    let rewind = state.last_rewind.as_ref()?;
    (rewind.session == *session).then_some(rewind.to_before_turn)
}

/// "turn 3", "turns 3 and 4" or "turns 3 to 6".
fn turns_phrase(numbers: &[u32], capital: bool) -> SharedString {
    match (numbers, capital) {
        ([], _) => SharedString::default(),
        ([one], true) => text!("Turn {turn}", turn = one),
        ([one], false) => text!("turn {turn}", turn = one),
        ([first, last], true) => text!("Turns {first} and {last}", first = first, last = last),
        ([first, last], false) => text!("turns {first} and {last}", first = first, last = last),
        ([first, .., last], true) => text!("Turns {first} to {last}", first = first, last = last),
        ([first, .., last], false) => text!("turns {first} to {last}", first = first, last = last),
    }
}

/// `agents/plugin/src/deepseek.rs` as `agents/…/deepseek.rs`.
fn short_path(path: &Path, roots: &[PathBuf]) -> String {
    let relative = roots
        .iter()
        .find_map(|root| path.strip_prefix(root).ok())
        .unwrap_or(path);
    let parts: Vec<_> = relative.iter().map(|part| part.to_string_lossy()).collect();
    match parts.as_slice() {
        [first, _, .., last] if parts.len() > 2 => format!("{first}/…/{last}"),
        _ => relative.display().to_string(),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn file_line(file: &RewindFile, roots: &[PathBuf]) -> SharedString {
    let path = short_path(&file.abs_path, roots);
    let change = match file.action {
        RewindAction::Restore => match file.turns.as_slice() {
            [turn] => text!("turn {turn}", turn = turn),
            turns => text!(
                "turns {turns}",
                turns = turns
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        },
        RewindAction::Delete => match file.turns.first() {
            Some(turn) => text!("removed, created in turn {turn}", turn = turn),
            None => text!("removed"),
        },
        RewindAction::Recreate => match file.turns.last() {
            Some(turn) => text!("brought back, deleted in turn {turn}", turn = turn),
            None => text!("brought back"),
        },
    };
    if file.includes_unreported_changes {
        let source = text!("command or other program");
        return format!("{path} · {change} · {source}").into();
    }
    format!("{path} · {change}").into()
}

/// The callout about files that stay as they are: its heading, and more when it helps.
fn kept_lines(plan: &RewindPlan) -> Vec<SharedString> {
    let names = |wanted: KeptReason| -> Vec<String> {
        plan.kept
            .iter()
            .filter(|kept| kept.reason == wanted)
            .map(|kept| file_name(&kept.abs_path))
            .collect()
    };
    let mut lines = Vec::new();
    match names(KeptReason::EditedSince).as_slice() {
        [] => {}
        [file] => lines.push(text!(
            "You edited {file} after the agent. Your edit is kept.",
            file = file
        )),
        files => lines.push(text!(
            "You edited {files} after the agent. Your edits are kept.",
            files = files.join(", ")
        )),
    }
    match names(KeptReason::EditedBetween).as_slice() {
        [] => {}
        [file] => lines.push(text!(
            "You edited {file} between the agent's changes. The file is kept as it is.",
            file = file
        )),
        files => lines.push(text!(
            "You edited {files} between the agent's changes. The files are kept as they are.",
            files = files.join(", ")
        )),
    }
    lines
}

fn limits(plan: Option<&RewindPlan>) -> SharedString {
    let mut parts = vec![text!(
        "Rewind restores files only. It can't undo commands that already ran or anything sent over the network."
    )];
    let Some(plan) = plan else {
        return parts.remove(0);
    };
    let unreported = plan
        .restore
        .iter()
        .filter(|file| file.includes_unreported_changes)
        .count();
    if unreported > 0 {
        parts.push(text!(
            "A command or another program also changed {count} of these files, and those changes are undone too.",
            count = unreported
        ));
    }
    let (large, other): (Vec<_>, Vec<_>) = plan
        .not_captured
        .iter()
        .partition(|(_, reason)| *reason == NotCapturedReason::TooLarge);
    match large.len() {
        0 => {}
        1 => parts.push(text!(
            "1 file over 2 MB wasn't captured and stays as it is."
        )),
        count => parts.push(text!(
            "{count} files over 2 MB weren't captured and stay as they are.",
            count = count
        )),
    }
    let unrecorded = plan
        .kept
        .iter()
        .filter(|kept| kept.reason == KeptReason::Unrecorded)
        .map(|kept| kept.abs_path.as_path());
    let other: Vec<_> = other
        .into_iter()
        .map(|(path, _)| path.as_path())
        .chain(unrecorded)
        .map(file_name)
        .collect();
    if !other.is_empty() {
        parts.push(text!(
            "Moon has no checkpoint it can use for {files}, so nothing changes there.",
            files = other.join(", ")
        ));
    }
    for (path, session) in &plan.changed_by_others {
        parts.push(text!(
            "{agent} changed {file} too, and that change stays.",
            agent = session.label,
            file = file_name(path)
        ));
    }
    if !plan.incomplete_turns.is_empty() {
        parts.push(text!(
            "Moon didn't see {turns} end, so files that only a command changed may be missing from this list.",
            turns = turns_phrase(&plan.incomplete_turns, false)
        ));
    }
    parts.join(" ").into()
}

impl RewindDialog {
    pub(crate) fn new(request: RewindRequest, cx: &mut Context<Self>) -> Self {
        let mut dialog = Self {
            request: Rc::new(request),
            plan: None,
            code: Half::Checking,
            conversation: Half::Checking,
            chosen: None,
            button: DialogButton::Cancel,
            running: false,
            error: None,
            focus_handle: cx.focus_handle(),
            opened_at: cx.background_executor().now(),
            checking: None,
        };
        dialog.check(cx);
        dialog
    }

    /// Finds out what each half of the rewind would do now.
    fn check(&mut self, cx: &mut Context<Self>) {
        self.plan = None;
        self.code = Half::Checking;
        self.conversation = Half::Checking;
        let request = self.request.clone();
        let plan = agent_changes(cx).map(|tracker| {
            let unavailable = tracker.read(cx).checkpoints_unavailable(cx);
            match unavailable {
                Some(reason) => Task::ready(Err(anyhow::anyhow!("checkpoints are off: {reason}"))),
                None => tracker.update(cx, |tracker, cx| {
                    tracker.rewind_plan(&request.session, request.turn.turn_no, cx)
                }),
            }
        });
        let conversation = session_conversations(cx).map(|conversations| {
            conversations.rewind_unavailable(&request.session, &request.turn, cx)
        });
        self.checking = Some(cx.spawn(async move |dialog, cx| {
            let plan = match plan {
                Some(plan) => plan.await,
                None => Err(anyhow::anyhow!("the review was turned off")),
            };
            let blocked = match conversation {
                Some(conversation) => conversation.await,
                None => Some(text!("Agent chats are turned off.")),
            };
            dialog
                .update(cx, |dialog, cx| {
                    dialog.code = match &plan {
                        Ok(plan) if !plan.restore.is_empty() => Half::Ready(()),
                        Ok(plan) if !plan.kept.is_empty() => Half::Unavailable(text!(
                            "Every file these turns changed stays as it is, so there is nothing to put back."
                        )),
                        Ok(_) => {
                            Half::Unavailable(text!("No file needs to change to undo these turns."))
                        }
                        Err(error) => Half::Unavailable(text!(
                            "Files can't go back: {error}.",
                            error = format!("{error:#}").trim_end_matches('.')
                        )),
                    };
                    dialog.plan = plan.ok();
                    dialog.conversation = match blocked {
                        Some(reason) => Half::Unavailable(reason),
                        None => Half::Ready(()),
                    };
                    cx.notify();
                })
                .log_err();
        }));
    }

    /// Why `mode` cannot be used, or `None` when it can.
    pub(crate) fn blocked(&self, mode: RewindMode) -> Option<SharedString> {
        let code = mode.includes_code().then(|| self.code.blocked()).flatten();
        code.or_else(|| {
            mode.includes_conversation()
                .then(|| self.conversation.blocked())
                .flatten()
        })
    }

    pub(crate) fn mode(&self) -> RewindMode {
        self.chosen
            .filter(|mode| self.blocked(*mode).is_none())
            .or_else(|| {
                RewindMode::ALL
                    .into_iter()
                    .find(|mode| self.blocked(*mode).is_none())
            })
            .or(self.chosen)
            .unwrap_or(RewindMode::CodeAndConversation)
    }

    fn can_rewind(&self) -> bool {
        !self.running && self.blocked(self.mode()).is_none()
    }

    fn choose(&mut self, mode: RewindMode, cx: &mut Context<Self>) {
        if self.blocked(mode).is_none() && !self.running {
            self.chosen = Some(mode);
            cx.notify();
        }
    }

    fn move_choice(&mut self, forward: bool, cx: &mut Context<Self>) {
        let available: Vec<_> = RewindMode::ALL
            .into_iter()
            .filter(|mode| self.blocked(*mode).is_none())
            .collect();
        let mode = self.mode();
        let Some(index) = available.iter().position(|available| *available == mode) else {
            return;
        };
        let target = if forward {
            index.saturating_add(1)
        } else {
            index.saturating_sub(1)
        };
        if let Some(target) = available.get(target) {
            self.choose(*target, cx);
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.running {
            cx.emit(DismissEvent);
        }
    }

    pub(crate) fn rewind(&mut self, cx: &mut Context<Self>) {
        if !self.can_rewind() {
            return;
        }
        let mode = self.mode();
        let plan = self.plan.clone().filter(|_| mode.includes_code());
        let request = self.request.clone();
        self.running = true;
        self.error = None;
        cx.notify();
        let rewind = cx.spawn(async move |dialog, cx| {
            let result = perform(&request, plan, mode.includes_conversation(), cx).await;
            dialog
                .update(cx, |dialog, cx| {
                    dialog.running = false;
                    match result {
                        Ok(()) => cx.emit(DismissEvent),
                        Err(error) => {
                            log::error!("rewind failed: {error:#}");
                            dialog.error = Some(text!(
                                "Nothing was rewound: {error}",
                                error = format!("{error:#}")
                            ));
                            dialog.button = DialogButton::Cancel;
                            dialog.check(cx);
                            cx.notify();
                        }
                    }
                })
                .log_err();
        });
        crate::remember_task(rewind);
    }

    fn choice(&self, mode: RewindMode, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();
        let turns = turns_phrase(&self.request.turn_numbers, false);
        let (id, title, detail) = match mode {
            RewindMode::CodeAndConversation => (
                "rewind-both",
                text!("Code and conversation"),
                text!(
                    "Files go back, and the agent forgets {turns}.",
                    turns = turns
                ),
            ),
            RewindMode::CodeOnly => (
                "rewind-code",
                text!("Code only"),
                text!("Files go back. The agent still remembers what it did."),
            ),
            RewindMode::ConversationOnly => (
                "rewind-conversation",
                text!("Conversation only"),
                text!("Files stay. The agent forgets {turns}.", turns = turns),
            ),
        };
        let blocked = self.blocked(mode);
        let enabled = blocked.is_none();
        let selected = enabled && self.mode() == mode;
        let detail = blocked.unwrap_or(detail);
        h_flex()
            .id(id)
            .role(Role::RadioButton)
            .aria_label(format!("{title}. {detail}"))
            .aria_selected(selected)
            .items_start()
            .gap(px(12.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .when(selected, |row| row.bg(colors.ghost_element_selected))
            .child(
                div()
                    .mt(px(3.0))
                    .size(px(14.0))
                    .flex_none()
                    .rounded_full()
                    .map(|dot| {
                        if selected {
                            dot.border(px(4.5)).border_color(moon.accent_human)
                        } else {
                            dot.border_1().border_color(moon.border_control)
                        }
                    }),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(20.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if enabled {
                                colors.text
                            } else {
                                colors.text_disabled
                            })
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(if enabled {
                                colors.text_muted
                            } else {
                                colors.text_placeholder
                            })
                            .child(detail),
                    ),
            )
            .when(enabled, |row| {
                row.cursor_pointer()
                    .on_click(cx.listener(move |dialog, _, _, cx| dialog.choose(mode, cx)))
            })
            .into_any_element()
    }

    fn files(&self, plan: &RewindPlan, cx: &App) -> AnyElement {
        let colors = cx.theme().colors();
        let count = plan.restore.len();
        v_flex()
            .gap(px(6.0))
            .text_color(colors.text_muted)
            .child(
                div()
                    .text_size(px(13.0))
                    .line_height(px(20.0))
                    .child(if count == 1 {
                        text!("1 file changes:")
                    } else {
                        text!("{count} files change:", count = count)
                    }),
            )
            .child(
                v_flex()
                    .id("rewind-files")
                    .role(Role::List)
                    .max_h(px(108.0))
                    .overflow_y_scroll()
                    .font_buffer(cx)
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .children(plan.restore.iter().enumerate().map(|(index, file)| {
                        let line = file_line(file, &self.request.roots);
                        h_flex()
                            .id(("rewind-file", index))
                            .role(Role::ListItem)
                            .aria_label(line.clone())
                            .flex_none()
                            .child(div().w(px(18.0)).flex_none().child(" •"))
                            .child(div().min_w_0().truncate().child(line))
                    })),
            )
            .into_any_element()
    }

    fn kept(&self, plan: &RewindPlan, cx: &App) -> Option<AnyElement> {
        let colors = cx.theme().colors();
        let status = cx.theme().status();
        let lines = kept_lines(plan);
        if lines.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .id("rewind-kept")
                .role(Role::Note)
                .aria_label(lines.join(" "))
                .items_start()
                .gap(px(12.0))
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .bg(status.warning_background)
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.0))
                        .line_height(px(20.0))
                        .text_color(status.warning)
                        .child("▲"),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .children(lines.into_iter().map(|line| {
                            div()
                                .text_size(px(13.0))
                                .line_height(px(20.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.text)
                                .child(line)
                        }))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .line_height(px(18.0))
                                .text_color(colors.text_muted)
                                .child(text!(
                                    "Moon never overwrites your own edits in a rewind. Open the file from Review if you want the checkpoint version."
                                )),
                        ),
                )
                .into_any_element(),
        )
    }

    #[cfg(test)]
    pub(crate) fn kept_for_test(&self) -> Vec<SharedString> {
        self.plan.as_ref().map(kept_lines).unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn files_for_test(&self) -> Vec<SharedString> {
        self.plan
            .iter()
            .flat_map(|plan| &plan.restore)
            .map(|file| file_line(file, &self.request.roots))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn limits_for_test(&self) -> SharedString {
        limits(self.plan.as_ref())
    }

    #[cfg(test)]
    pub(crate) fn error_for_test(&self) -> Option<SharedString> {
        self.error.clone()
    }

    fn primary_label(&self) -> SharedString {
        match self.request.turn_numbers.len() {
            1 => text!("Rewind 1 turn"),
            count => text!("Rewind {count} turns", count = count),
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        match event.keystroke.key.as_str() {
            "up" => self.move_choice(false, cx),
            "down" => self.move_choice(true, cx),
            "tab" | "left" | "right" => {
                self.button = match self.button {
                    DialogButton::Cancel => DialogButton::Rewind,
                    DialogButton::Rewind => DialogButton::Cancel,
                };
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// Rewinds the files and then the conversation. When the second half fails the first is put
/// back, so that a rewind never stops halfway.
async fn perform(
    request: &RewindRequest,
    plan: Option<RewindPlan>,
    conversation: bool,
    cx: &mut gpui::AsyncApp,
) -> Result<()> {
    let tracker = cx
        .update(|cx| agent_changes(cx))
        .context("the review was turned off")?;
    let decision = match plan {
        Some(plan) => Some(
            tracker
                .update(cx, |tracker, cx| tracker.rewind(plan, cx))
                .await?
                .decision,
        ),
        None => None,
    };
    if conversation {
        let forget = cx.update(|cx| {
            session_conversations(cx)
                .map(|conversations| conversations.rewind(&request.session, &request.turn, cx))
        });
        let forgotten = match forget {
            Some(forget) => forget.await,
            None => Err(anyhow::anyhow!("agent chats are turned off")),
        };
        if let Err(error) = forgotten {
            if let Some(decision) = decision {
                tracker
                    .update(cx, |tracker, cx| tracker.undo(decision, cx))
                    .await
                    .with_context(|| {
                        format!("{error:#}. The files did go back, and Moon couldn't return them")
                    })?;
            }
            return Err(error);
        }
    }
    cx.update(|cx| {
        offer_undo(request, decision, conversation, cx);
        crate::schedule_editor_notify(cx);
        tracker.update(cx, |_, cx| {
            cx.emit(ChangeEvent::TurnsChanged {
                session: request.session.clone(),
            });
        });
    });
    Ok(())
}

fn offer_undo(
    request: &RewindRequest,
    decision: Option<DecisionId>,
    conversation: bool,
    cx: &mut App,
) {
    let Some(state) = review_state() else {
        return;
    };
    let previous = state.borrow_mut().last_rewind.take();
    if let Some(previous) = previous {
        workspace_spi::retract_notice(cx, previous.notice);
    }
    let turn = request.turn.turn_no;
    let notice = post(
        NoticeKind::Success,
        text!("Rewound to before turn {turn}", turn = turn),
        None,
        true,
        cx,
    );
    state.borrow_mut().last_rewind = Some(LastRewind {
        session: request.session.clone(),
        to_before_turn: turn,
        decision,
        conversation,
        notice,
    });
}

fn post(
    kind: NoticeKind,
    title: SharedString,
    body: Option<SharedString>,
    undo: bool,
    cx: &mut App,
) -> NoticeId {
    workspace_spi::post_notice(
        cx,
        Notice {
            source: NoticeSource::Moon,
            kind,
            title,
            body,
            actions: if undo {
                smallvec![NoticeAction {
                    label: text!("Undo"),
                    action: Box::new(UndoRewind),
                    style: NoticeActionStyle::PrimaryHuman,
                    keybinding_context: None,
                }]
            } else {
                Default::default()
            },
            dedupe_key: Some("agent.review.rewind".into()),
            target: None,
            created_at: Instant::now(),
        },
    )
}

pub(crate) fn undo_last_rewind(cx: &mut App) {
    let Some(rewind) = review_state().and_then(|state| state.borrow_mut().last_rewind.take())
    else {
        return;
    };
    let Some(tracker) = agent_changes(cx) else {
        return;
    };
    let undo = cx.spawn(async move |cx| {
        let files = match rewind.decision {
            Some(decision) => {
                tracker
                    .update(cx, |tracker, cx| tracker.undo(decision, cx))
                    .await
            }
            None => Ok(()),
        };
        let conversation = if files.is_ok() && rewind.conversation {
            let undo = cx.update(|cx| {
                session_conversations(cx)
                    .map(|conversations| conversations.undo_rewind(&rewind.session, cx))
            });
            match undo {
                Some(undo) => undo.await,
                None => Err(anyhow::anyhow!("agent chats are turned off")),
            }
        } else {
            Ok(())
        };
        cx.update(|cx| {
            workspace_spi::retract_notice(cx, rewind.notice);
            let failure = match (files, conversation) {
                (Err(error), _) => Some((text!("The rewind wasn't undone"), error)),
                (Ok(()), Err(error)) if rewind.decision.is_some() => Some((
                    text!("The files are back, but the conversation isn't"),
                    error,
                )),
                (Ok(()), Err(error)) => Some((text!("The rewind wasn't undone"), error)),
                (Ok(()), Ok(())) => None,
            };
            if let Some((title, error)) = failure {
                log::error!("could not undo a rewind: {error:#}");
                post(
                    NoticeKind::Error,
                    title,
                    Some(format!("{error:#}").into()),
                    false,
                    cx,
                );
            }
            crate::schedule_editor_notify(cx);
            tracker.update(cx, |_, cx| {
                cx.emit(ChangeEvent::TurnsChanged {
                    session: rewind.session,
                });
            });
        });
    });
    crate::remember_task(undo);
}

impl EventEmitter<DismissEvent> for RewindDialog {}

impl Focusable for RewindDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for RewindDialog {
    fn render_bare(&self) -> bool {
        true
    }
}

impl Render for RewindDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let opacity = match sample_dialog_scrim_opacity(
            now.saturating_duration_since(self.opened_at),
            ModalVariant::Confirm,
            cx.reduce_motion(),
        ) {
            Some(opacity) => {
                window.request_animation_frame();
                opacity
            }
            None => 1.0,
        };
        let turns = turns_phrase(&self.request.turn_numbers, true);
        let intro = if self.request.turn_numbers.len() == 1 {
            text!(
                "{turns} is undone. You can undo the rewind from the toast or the Turns list.",
                turns = turns
            )
        } else {
            text!(
                "{turns} are undone. You can undo the rewind from the toast or the Turns list.",
                turns = turns
            )
        };
        let mut content = v_flex().gap(px(12.0)).child(
            v_flex()
                .id("rewind-modes")
                .role(Role::RadioGroup)
                .aria_label(text!("What to rewind"))
                .gap(px(2.0))
                .children(RewindMode::ALL.map(|mode| self.choice(mode, cx))),
        );
        let mode = self.mode();
        let plan = self.plan.as_ref().filter(|_| mode.includes_code());
        if let Some(plan) = plan.filter(|plan| !plan.restore.is_empty()) {
            content = content.child(self.files(plan, cx));
        }
        // Without a file to put back, the kept files are what explains the missing choice.
        let explains = self
            .plan
            .as_ref()
            .filter(|plan| mode.includes_code() || plan.restore.is_empty());
        if let Some(kept) = explains.and_then(|plan| self.kept(plan, cx)) {
            content = content.child(kept);
        }
        let colors = cx.theme().colors();
        if mode.includes_code() {
            content = content.child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(colors.text_placeholder)
                    .child(limits(plan)),
            );
        }
        if let Some(error) = &self.error {
            content = content.child(
                div()
                    .id("rewind-error")
                    .role(Role::Alert)
                    .aria_label(error.clone())
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(cx.theme().status().error)
                    .child(error.clone()),
            );
        }
        let dialog = MoonDialog::new(
            "rewind-dialog",
            text!(
                "Rewind to before turn {turn}?",
                turn = self.request.turn.turn_no
            ),
        )
        .variant(ModalVariant::Confirm)
        .size(ModalSize::Medium)
        .show_dismiss(false)
        .body(intro)
        .child(content)
        .footer_action(
            h_flex().gap(px(6.0)).child(Kbd::new("esc")).child(
                Button::new("rewind-cancel", text!("Cancel"))
                    .style(ButtonStyle::Secondary)
                    .size(ButtonSize::Medium)
                    .disabled(self.running)
                    .toggle_state(self.button == DialogButton::Cancel)
                    .on_click(cx.listener(|dialog, _, _, cx| dialog.cancel(cx))),
            ),
        )
        .footer_action(
            Button::new("rewind-confirm", self.primary_label())
                .style(ButtonStyle::PrimaryHuman)
                .size(ButtonSize::Medium)
                .disabled(!self.can_rewind())
                .toggle_state(self.button == DialogButton::Rewind)
                .on_click(cx.listener(|dialog, _, _, cx| dialog.rewind(cx))),
        );

        v_flex()
            .id("rewind-dialog-scrim")
            .occlude()
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .bg(ModalVariant::Confirm.scrim_color(cx).opacity(opacity))
            .key_context("RewindDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|dialog, _: &menu::Cancel, _, cx| dialog.cancel(cx)))
            .on_action(
                cx.listener(|dialog, _: &menu::Confirm, _, cx| match dialog.button {
                    DialogButton::Cancel => dialog.cancel(cx),
                    DialogButton::Rewind => dialog.rewind(cx),
                }),
            )
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .opacity(opacity)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(dialog),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_and_paths_read_as_in_the_design() {
        assert_eq!(turns_phrase(&[3, 4], true).as_ref(), "Turns 3 and 4");
        assert_eq!(turns_phrase(&[4], false).as_ref(), "turn 4");
        assert_eq!(turns_phrase(&[3, 4, 5], false).as_ref(), "turns 3 to 5");
        let roots = [PathBuf::from("/moon")];
        assert_eq!(
            short_path(Path::new("/moon/agents/a/src/deepseek.rs"), &roots),
            "agents/…/deepseek.rs"
        );
        assert_eq!(
            short_path(Path::new("/moon/src/main.rs"), &roots),
            "src/main.rs"
        );
    }

    #[test]
    fn large_files_and_other_agents_are_mentioned() {
        let session = |label: &'static str| SessionKey {
            session_id: label.into(),
            provider: "test".into(),
            label: label.into(),
        };
        let plan = RewindPlan {
            session: session("DeepSeek"),
            to_before_turn_no: 3,
            turns: vec![3, 4],
            restore: Vec::new(),
            kept: Vec::new(),
            not_captured: vec![
                (PathBuf::from("/a/big.bin"), NotCapturedReason::TooLarge),
                (PathBuf::from("/a/link"), NotCapturedReason::NotAFile),
            ],
            changed_by_others: vec![(PathBuf::from("/a/lib.rs"), session("Claude"))],
            incomplete_turns: vec![4],
        };
        assert_eq!(
            limits(Some(&plan)).as_ref(),
            "Rewind restores files only. It can't undo commands that already ran or anything sent over the network. 1 file over 2 MB wasn't captured and stays as it is. Moon has no checkpoint it can use for link, so nothing changes there. Claude changed lib.rs too, and that change stays. Moon didn't see turn 4 end, so files that only a command changed may be missing from this list."
        );
    }
}
