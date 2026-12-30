//! Pieces that several screens share: status chips, agent rows, pane titles.

use std::{path::Path, rc::Rc};

use chrono::{DateTime, Local, NaiveDate};
use gpui::{AnyElement, App, ClickEvent, FontWeight, Hsla, IntoElement, Window};
use studio_core::{board::Board, model::*};
use ui::{PhaseLoader, PhaseLoaderVariant, StatusGlyph, StatusGlyphKind, Tooltip, prelude::*};

pub type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub fn studio_name(studio: StudioKind) -> SharedString {
    match studio {
        StudioKind::Research => ui_text::text!("Research"),
        StudioKind::Plan => ui_text::text!("Plan"),
        StudioKind::SolutionDesign => ui_text::text!("Solution Design"),
        StudioKind::UiUxDesign => ui_text::text!("UI/UX Design"),
        StudioKind::Build => ui_text::text!("Build"),
        StudioKind::Test => ui_text::text!("Test"),
        StudioKind::Release => ui_text::text!("Release"),
    }
}

/// The handover file a Studio writes, if it writes one.
pub fn studio_file(studio: StudioKind) -> Option<ArtifactFile> {
    match studio {
        StudioKind::Research => Some(ArtifactFile::Research),
        StudioKind::Plan => Some(ArtifactFile::Prd),
        StudioKind::SolutionDesign => Some(ArtifactFile::Solution),
        StudioKind::UiUxDesign => Some(ArtifactFile::Ux),
        StudioKind::Build => None,
        StudioKind::Test => Some(ArtifactFile::TestReport),
        StudioKind::Release => Some(ArtifactFile::Release),
    }
}

/// The name shown for a project: the folder the person opened.
pub fn project_name(project: &Project) -> SharedString {
    let folder = if project.app_dir.as_os_str().is_empty() {
        &project.root
    } else {
        &project.app_dir
    };
    folder
        .file_name()
        .unwrap_or(folder.as_os_str())
        .to_string_lossy()
        .into_owned()
        .into()
}

pub fn file_label(path: &Path) -> SharedString {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
        .into()
}

/// The shape in front of a thread or a session. It never relies on color alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    NotStarted,
    /// `step` counts from 1.
    Working {
        step: usize,
        total: usize,
    },
    NeedsYou,
    Done,
    Paused,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub mark: Mark,
    pub label: SharedString,
}

impl Status {
    fn new(mark: Mark, label: impl Into<SharedString>) -> Self {
        Self {
            mark,
            label: label.into(),
        }
    }
}

fn local_day(at: Millis) -> Option<NaiveDate> {
    DateTime::from_timestamp_millis(at).map(|time| time.with_timezone(&Local).date_naive())
}

/// "today", "yesterday", or "3 Dec".
pub fn day_label(at: Millis, now: Millis) -> SharedString {
    let (Some(day), Some(today)) = (local_day(at), local_day(now)) else {
        return SharedString::default();
    };
    match (today - day).num_days() {
        0 => ui_text::text!("today"),
        1 => ui_text::text!("yesterday"),
        _ => day.format("%-d %b").to_string().into(),
    }
}

/// The session of the thread's current version that runs or will run next.
pub fn live_session<'a>(board: &'a Board, thread: &Thread) -> Option<&'a Session> {
    board
        .sessions
        .values()
        .filter(|session| {
            session.thread == thread.id
                && session.version == thread.version
                && matches!(
                    session.state,
                    SessionState::Waiting
                        | SessionState::Running
                        | SessionState::NeedsYou
                        | SessionState::Paused
                )
        })
        .min_by_key(|session| {
            thread
                .route
                .iter()
                .position(|studio| *studio == session.studio)
        })
}

fn route_position(thread: &Thread, studio: StudioKind) -> (usize, usize) {
    let step = thread
        .route
        .iter()
        .position(|other| *other == studio)
        .map_or(1, |index| index + 1);
    (step, thread.route.len().max(step))
}

pub(crate) fn card_label(body: &CardBody) -> SharedString {
    match body {
        CardBody::Question { .. } => ui_text::text!("Has a question"),
        CardBody::Build { .. } => ui_text::text!("Build it?"),
        CardBody::Look { .. } => ui_text::text!("Ready to look at"),
        CardBody::Ready(_) => ui_text::text!("Ready to merge"),
        CardBody::Stuck { .. } => ui_text::text!("Stuck"),
        CardBody::Limit { .. } => ui_text::text!("Reached a limit"),
        CardBody::Allow(_) => ui_text::text!("Asks to be allowed"),
        CardBody::Conflict { .. } => ui_text::text!("Has a conflict"),
        CardBody::Stopped { .. } => ui_text::text!("Stopped"),
        CardBody::Project { .. } => ui_text::text!("Check the project"),
    }
}

pub fn thread_status(board: &Board, thread: &Thread, now: Millis) -> Status {
    match &thread.state {
        ThreadState::Later { .. } => Status::new(
            Mark::NotStarted,
            ui_text::text!("Saved {day}", day = day_label(thread.created_at, now)),
        ),
        ThreadState::Waiting => Status::new(Mark::NotStarted, ui_text::text!("Waits for its turn")),
        ThreadState::Working => match live_session(board, thread) {
            Some(session) => {
                let (step, total) = route_position(thread, session.studio);
                Status::new(
                    Mark::Working { step, total },
                    ui_text::text!(
                        "{studio}, {step} of {total}",
                        studio = studio_name(session.studio),
                        step = step,
                        total = total
                    ),
                )
            }
            None => Status::new(
                Mark::Working { step: 1, total: 2 },
                ui_text::text!("Working"),
            ),
        },
        ThreadState::NeedsYou => {
            let label = board
                .cards
                .values()
                .find(|card| card.state == CardState::Open && card.thread == Some(thread.id))
                .map_or_else(
                    || ui_text::text!("Needs you"),
                    |card| card_label(&card.body),
                );
            Status::new(Mark::NeedsYou, label)
        }
        ThreadState::Ready => Status::new(Mark::NeedsYou, ui_text::text!("Ready to merge")),
        ThreadState::Paused { .. } => Status::new(Mark::Paused, ui_text::text!("Paused")),
        ThreadState::Merging => Status::new(
            Mark::Working {
                step: thread.route.len(),
                total: thread.route.len().max(1),
            },
            ui_text::text!("Merging"),
        ),
        ThreadState::Done { at } => Status::new(
            Mark::Done,
            ui_text::text!("Done {day}", day = day_label(*at, now)),
        ),
        ThreadState::Deleted { .. } => Status::new(Mark::Paused, ui_text::text!("Deleted")),
    }
}

pub fn status_mark(id: impl Into<ElementId>, mark: Mark, cx: &App) -> AnyElement {
    let glyph = match mark {
        Mark::NotStarted => StatusGlyph::new(StatusGlyphKind::NewMoon).into_any_element(),
        Mark::Working { step, total } => {
            PhaseLoader::determinate(id, step as f32 / total.max(1) as f32)
                .size(px(11.))
                .variant(PhaseLoaderVariant::Agent)
                .into_any_element()
        }
        Mark::NeedsYou => StatusGlyph::new(StatusGlyphKind::AgentNeedsYou)
            .color(cx.theme().moon().accent_agent)
            .into_any_element(),
        Mark::Done => StatusGlyph::new(StatusGlyphKind::Success).into_any_element(),
        Mark::Paused => StatusGlyph::new(StatusGlyphKind::Denied).into_any_element(),
    };
    h_flex()
        .flex_none()
        .w(px(12.))
        .justify_center()
        .child(glyph)
        .into_any_element()
}

pub fn status_color(status: &Status, cx: &App) -> Hsla {
    if status.mark == Mark::NeedsYou {
        cx.theme().moon().accent_agent_text
    } else {
        cx.theme().colors().text_muted
    }
}

/// Mark and label together.
pub fn status_chip(id: impl Into<ElementId>, status: &Status, cx: &App) -> AnyElement {
    h_flex()
        .gap(px(6.))
        .items_center()
        .child(status_mark(id, status.mark, cx))
        .child(
            div()
                .text_size(rems_from_px(12_f32))
                .text_color(status_color(status, cx))
                .child(status.label.clone()),
        )
        .into_any_element()
}

/// The capitals above a group, such as "SESSIONS".
pub fn section_label(label: SharedString, cx: &App) -> Div {
    div()
        .text_size(rems_from_px(11_f32))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().colors().text_placeholder)
        .child(label.to_uppercase())
}

/// What the person wrote: the block with the bar beside it.
pub fn person_block(text: SharedString, attachments: &[SharedString], cx: &App) -> Div {
    let colors = cx.theme().colors();
    v_flex()
        .w_full()
        .gap(px(4.))
        .pl(px(12.))
        .border_l_2()
        .border_color(cx.theme().moon().accent_human)
        .child(section_label(ui_text::text!("You"), cx))
        .child(
            div()
                .text_size(rems_from_px(14_f32))
                .text_color(colors.text)
                .child(text),
        )
        .when(!attachments.is_empty(), |this| {
            this.child(
                h_flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(attachments.iter().map(|name| {
                        h_flex()
                            .gap(px(4.))
                            .px(px(6.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(colors.border)
                            .text_size(rems_from_px(12_f32))
                            .text_color(colors.text_muted)
                            .child(Icon::new(IconName::Image).size(IconSize::XSmall))
                            .child(name.clone())
                    })),
            )
        })
}

/// What Main Agent said, under its name and color (`FR-CHAT-06`).
pub fn main_agent_block(text: SharedString, cx: &App) -> Div {
    let color = cx.theme().moon().accent_agent_text;
    v_flex()
        .w_full()
        .gap(px(4.))
        .child(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(
                    Icon::new(IconName::Sparkle)
                        .size(IconSize::Small)
                        .color(Color::Custom(color)),
                )
                .child(section_label(ui_text::text!("Main Agent"), cx).text_color(color)),
        )
        .when(!text.is_empty(), |this| {
            this.child(
                div()
                    .text_size(rems_from_px(14_f32))
                    .text_color(cx.theme().colors().text)
                    .child(text),
            )
        })
}

/// One message, drawn by who it is from. The chat and a thread show it the same way.
pub(crate) fn message_block(
    from: MessageFrom,
    text: SharedString,
    attachments: &[SharedString],
    cx: &App,
) -> Div {
    match from {
        MessageFrom::Person => person_block(text, attachments, cx),
        MessageFrom::MainAgent => main_agent_block(text, cx),
        // Moon's own messages may carry nothing but a card.
        MessageFrom::Moon => v_flex()
            .w_full()
            .text_size(rems_from_px(13_f32))
            .text_color(cx.theme().colors().text_muted)
            .when(!text.is_empty(), |this| this.child(text)),
    }
}

fn provider_icon(provider: &str) -> IconName {
    if provider.contains("claude") {
        IconName::AgentClaude
    } else if provider.contains("codex") {
        IconName::AgentCodex
    } else {
        IconName::Sparkle
    }
}

/// "claude-opus-5-6" reads as "Claude Opus 5.6": the version's parts are joined by a dot.
pub fn model_label(model: &str) -> SharedString {
    let mut label = String::new();
    let mut after_number = false;
    for part in model.split('-').filter(|part| !part.is_empty()) {
        let number = part
            .chars()
            .all(|letter| letter.is_ascii_digit() || letter == '.');
        if !label.is_empty() {
            label.push(if number && after_number { '.' } else { ' ' });
        }
        if part == "gpt" {
            label.push_str("GPT");
        } else {
            let mut letters = part.chars();
            label.extend(letters.next().map(|first| first.to_ascii_uppercase()));
            label.push_str(letters.as_str());
        }
        after_number = number;
    }
    label.into()
}

pub fn model_icon(provider: &str) -> Icon {
    Icon::new(provider_icon(provider)).size(IconSize::Small)
}

/// One line of an agent's log: who, and what it did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLine {
    pub provider: SharedString,
    pub name: SharedString,
    pub text: SharedString,
}

pub fn agent_line(line: &AgentLine, cx: &App) -> Div {
    let colors = cx.theme().colors();
    h_flex()
        .w_full()
        .gap(px(6.))
        .items_start()
        .text_size(rems_from_px(12_f32))
        .child(model_icon(&line.provider).color(Color::Muted))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .flex_wrap()
                .gap(px(4.))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.text)
                        .child(line.name.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .max_w_full()
                        .text_color(colors.text_muted)
                        .child(line.text.clone()),
                ),
        )
}

/// The head of the pane: what is open, its status, and the button that closes it.
pub fn pane_header(
    title: SharedString,
    number: Option<i64>,
    status: Option<&Status>,
    on_close: ClickHandler,
    cx: &App,
) -> Div {
    let colors = cx.theme().colors();
    h_flex()
        .w_full()
        .flex_none()
        .h(px(40.))
        .px(px(16.))
        .gap(px(8.))
        .items_center()
        .border_b_1()
        .border_color(colors.border)
        .when_some(status, |this, status| {
            this.child(status_mark("studio-pane-mark", status.mark, cx))
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(rems_from_px(13_f32))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text)
                .child(title),
        )
        .when_some(number, |this, number| {
            this.child(
                div()
                    .text_size(rems_from_px(12_f32))
                    .text_color(colors.text_placeholder)
                    .child(format!("#{number}")),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(rems_from_px(12_f32))
                .when_some(status, |this, status| {
                    this.text_color(status_color(status, cx))
                        .child(status.label.clone())
                }),
        )
        .child(
            IconButton::new("studio-pane-close", IconName::Close)
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::text(ui_text::text!("Close")))
                .on_click(move |event, window, cx| on_close(event, window, cx)),
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDetail {
    /// "Reads your request, PRD.md."
    pub reads: SharedString,
    pub lines: Vec<AgentLine>,
}

/// One Studio of a thread's route (`FR-SES-06`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub studio: StudioKind,
    pub mark: Mark,
    pub summary: Option<SharedString>,
    pub file: Option<SharedString>,
    /// How long it took, or why it is not running. Empty before it starts.
    pub trailing: SharedString,
    /// Empty when the session has never run, so there is nothing to open.
    pub detail: Option<SessionDetail>,
}

fn minutes(from: Millis, to: Millis) -> SharedString {
    ui_text::text!("{minutes} min", minutes = ((to - from).max(0) / 60_000))
}

fn session_detail(
    board: &Board,
    thread: &Thread,
    session: &Session,
    doing: &dyn Fn(AgentRunId) -> Option<SharedString>,
) -> Option<SessionDetail> {
    session.started_at?;
    let earlier = thread
        .route
        .iter()
        .take_while(|studio| **studio != session.studio)
        .filter(|studio| {
            board.sessions.values().any(|other| {
                other.thread == thread.id
                    && other.version == session.version
                    && other.studio == **studio
                    && other.state == SessionState::Done
            })
        })
        .filter_map(|studio| studio_file(*studio));
    let mut inputs = vec![ui_text::text!("your request").to_string()];
    inputs.extend(earlier.map(|file| file.file_name().to_string()));
    let lines = board
        .agent_runs
        .values()
        .filter(|run| {
            board
                .step_runs
                .get(&run.step_run)
                .is_some_and(|step| step.session == session.id)
        })
        .filter_map(|run| {
            let text = run
                .outcome
                .as_ref()
                .map(|outcome| SharedString::from(outcome.summary.clone()))
                .or_else(|| doing(run.id))
                .or_else(|| {
                    run.task
                        .as_ref()
                        .map(|task| SharedString::from(task.title.clone()))
                })?;
            Some(AgentLine {
                provider: run.provider.clone().into(),
                name: run.agent.clone().into(),
                text,
            })
        })
        .collect();
    Some(SessionDetail {
        reads: ui_text::text!("Reads {inputs}.", inputs = inputs.join(", ")),
        lines,
    })
}

/// The route of a thread as rows, in order.
pub fn session_rows(
    board: &Board,
    thread: &Thread,
    now: Millis,
    doing: &dyn Fn(AgentRunId) -> Option<SharedString>,
) -> Vec<SessionRow> {
    thread
        .route
        .iter()
        .map(|&studio| {
            let session = board.sessions.values().rfind(|session| {
                session.thread == thread.id
                    && session.version == thread.version
                    && session.studio == studio
                    && session.state != SessionState::Dropped
            });
            let Some(session) = session else {
                return SessionRow {
                    studio,
                    mark: Mark::NotStarted,
                    summary: None,
                    file: None,
                    trailing: SharedString::default(),
                    detail: None,
                };
            };
            let (step, total) = route_position(thread, studio);
            let started = session.started_at.unwrap_or(now);
            let (mark, trailing) = match session.state {
                SessionState::Waiting if thread.state == ThreadState::Waiting => {
                    (Mark::NotStarted, ui_text::text!("Waits for its turn"))
                }
                SessionState::Waiting | SessionState::Dropped => {
                    (Mark::NotStarted, SharedString::default())
                }
                SessionState::Running => (Mark::Working { step, total }, minutes(started, now)),
                SessionState::NeedsYou => (Mark::NeedsYou, ui_text::text!("Waits for you")),
                SessionState::Paused => (Mark::Paused, ui_text::text!("Paused")),
                SessionState::OnHold => (Mark::Paused, ui_text::text!("Waits for the fix")),
                SessionState::Done => (
                    Mark::Done,
                    minutes(started, session.ended_at.unwrap_or(started)),
                ),
            };
            let wrote = matches!(session.state, SessionState::Done | SessionState::NeedsYou);
            SessionRow {
                studio,
                mark,
                summary: session.summary.clone().map(Into::into),
                file: studio_file(studio)
                    .filter(|_| wrote)
                    .map(|file| file.file_name().into()),
                trailing,
                detail: session_detail(board, thread, session, doing),
            }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionAction {
    Toggle,
    OpenFile,
    OpenSetup,
}

pub type SessionHandler = Rc<dyn Fn(StudioKind, SessionAction, &mut Window, &mut App)>;

pub fn session_row(row: &SessionRow, open: bool, handler: &SessionHandler, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let index = row.studio as usize;
    let studio = row.studio;
    let on = |action: SessionAction| {
        let handler = handler.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            handler(studio, action, window, cx);
        }
    };
    let head = h_flex()
        .id(("studio-session", index))
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .gap(px(8.))
        .items_center()
        .child(status_mark(("studio-session-mark", index), row.mark, cx))
        .child(
            div()
                .flex_none()
                .text_size(rems_from_px(13_f32))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text)
                .child(studio_name(row.studio)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(rems_from_px(12_f32))
                .text_color(colors.text_placeholder)
                .children(row.summary.clone()),
        )
        .when_some(row.file.clone(), |this, file| {
            this.child(
                Button::new(("studio-session-file", index), file)
                    .label_size(LabelSize::Small)
                    .on_click(on(SessionAction::OpenFile)),
            )
        })
        .child(
            div()
                .flex_none()
                .text_size(rems_from_px(12_f32))
                .text_color(if row.mark == Mark::NeedsYou {
                    cx.theme().moon().accent_agent_text
                } else {
                    colors.text_muted
                })
                .child(row.trailing.clone()),
        )
        .when(row.detail.is_some(), |this| {
            this.cursor_pointer().on_click(on(SessionAction::Toggle))
        });
    v_flex()
        .w_full()
        .child(head)
        .when_some(row.detail.as_ref().filter(|_| open), |this, detail| {
            this.child(
                v_flex()
                    .debug_selector(|| "studio-session-detail".into())
                    .w_full()
                    .pl(px(32.))
                    .pr(px(12.))
                    .pb(px(10.))
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(rems_from_px(12_f32))
                                    .text_color(colors.text_placeholder)
                                    .child(detail.reads.clone()),
                            )
                            .child(
                                Button::new(
                                    ("studio-session-setup", index),
                                    ui_text::text!("Studio setup"),
                                )
                                .label_size(LabelSize::Small)
                                .color(Color::Muted)
                                .on_click(on(SessionAction::OpenSetup)),
                            ),
                    )
                    .children(detail.lines.iter().map(|line| agent_line(line, cx))),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_model_names_read_as_names() {
        assert_eq!(model_label("claude-opus-5-6"), "Claude Opus 5.6");
        assert_eq!(model_label("gpt-6.3-astra"), "GPT 6.3 Astra");
        assert_eq!(model_label("sonnet"), "Sonnet");
    }
}
