//! The chat with Main Agent.

use std::{path::PathBuf, rc::Rc};

use gpui::{
    AnyElement, AnyView, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FollowMode,
    FontWeight, IntoElement, ListAlignment, ListState, Render, Subscription, WeakEntity, Window,
    list,
};
use studio_core::{board::Board, model::*};
use studio_engine::engine::{Command, StudioEngine};
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;

use crate::{
    composer::{Composer, ComposerEvent, DraftKey},
    layer::CardContent,
    parts::{self, Status, file_label, message_block, project_name, status_mark, thread_status},
};

const COLUMN_WIDTH: f32 = 720.;
const EMPTY_WIDTH: f32 = 560.;

pub fn placeholder() -> SharedString {
    ui_text::text!("Describe what you want, or paste a whole list")
}

/// What the empty chat offers to start with: one thing, one question, one list.
pub fn examples() -> [SharedString; 3] {
    [
        ui_text::text!("Add a way to export my data as a CSV file"),
        ui_text::text!("Would a dark theme be worth adding?"),
        ui_text::text!(
            "Search the list by name. Remember the last filter. A printable summary one day"
        ),
    ]
}

/// What is missing before Studio can work, such as a CLI that is signed in.
#[derive(Clone)]
pub struct NotReady {
    pub sentence: SharedString,
    pub button: SharedString,
    pub on_click: Rc<dyn Fn(&mut Window, &mut App)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThreadRow {
    pub thread: ThreadId,
    pub name: SharedString,
    pub status: Status,
    pub reason: SharedString,
    /// Set when the reason has to be written out under the row (`FR-ROUTE-01`).
    pub show_reason: bool,
}

/// A card in one line, for when the whole card is not drawn here.
#[derive(Clone, Debug, PartialEq)]
pub struct CardLine {
    pub card: CardId,
    pub thread: Option<ThreadId>,
    pub title: SharedString,
    pub text: SharedString,
    pub open: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatRow {
    pub message: MessageId,
    pub from: MessageFrom,
    pub text: SharedString,
    pub attachments: Vec<SharedString>,
    pub state: MessageState,
    pub threads: Vec<ThreadRow>,
    pub card: Option<CardLine>,
}

pub fn card_line(board: &Board, card: &Card) -> CardLine {
    let title = card
        .thread
        .and_then(|thread| board.threads.get(&thread))
        .map_or_else(
            || {
                board
                    .projects
                    .get(&card.project)
                    .map_or_else(SharedString::default, project_name)
            },
            |thread| thread.name.clone().into(),
        );
    let text = match (card.state, &card.body) {
        (CardState::Withdrawn, _) => ui_text::text!(
            "No longer needed: {reason}",
            reason = card.withdrawn_because.as_deref().unwrap_or_default()
        ),
        (CardState::Answered, _) => answered_text(card),
        (CardState::Open, CardBody::Question { question, .. }) => question.clone().into(),
        (CardState::Open, CardBody::Project { .. }) => ui_text::text!(
            "Check these once for {project}",
            project = title.to_string()
        ),
        (CardState::Open, body) => parts::card_label(body),
    };
    CardLine {
        card: card.id,
        thread: card.thread,
        title,
        text,
        open: card.state == CardState::Open,
    }
}

fn answered_text(card: &Card) -> SharedString {
    let answer = match (&card.body, &card.answer) {
        (CardBody::Question { options, .. }, Some(CardAnswer::Option { index })) => options
            .get(*index)
            .map_or("", |option| option.label.as_str()),
        (_, Some(CardAnswer::Text { text })) => text,
        (_, Some(CardAnswer::Merge)) => return ui_text::text!("Merged"),
        _ => return ui_text::text!("Answered"),
    };
    ui_text::text!("You answered: {answer}", answer = answer)
}

/// The messages of the project's chat, oldest first. What was typed in a thread's pane stays
/// there.
pub fn chat_rows(board: &Board, project: ProjectId, now: Millis) -> Vec<ChatRow> {
    let mut messages: Vec<&Message> = board
        .messages
        .values()
        .filter(|message| message.project == project && message.thread.is_none())
        .collect();
    messages.sort_by_key(|message| (message.at, message.id));
    messages
        .into_iter()
        .map(|message| {
            let created: Vec<&Thread> = message
                .created_threads
                .iter()
                .filter_map(|thread| board.threads.get(thread))
                .filter(|thread| !matches!(thread.state, ThreadState::Deleted { .. }))
                .collect();
            // With several threads the reply sums their reasons up; a single one must not be
            // left without it.
            let only_one = created.len() == 1;
            let threads = created
                .into_iter()
                .map(|thread| ThreadRow {
                    thread: thread.id,
                    name: thread.name.clone().into(),
                    status: thread_status(board, thread, now),
                    reason: thread.route_reason.clone().into(),
                    show_reason: only_one && !message.text.contains(&thread.route_reason),
                })
                .collect();
            ChatRow {
                message: message.id,
                from: message.from,
                text: message.text.clone().into(),
                attachments: message
                    .attachments
                    .iter()
                    .map(|path| file_label(path))
                    .collect(),
                state: message.state,
                threads,
                card: message
                    .card
                    .and_then(|card| board.cards.get(&card))
                    .map(|card| card_line(board, card)),
            }
        })
        .collect()
}

/// The open `CARD-PROJECT`, if no message carries it.
fn project_card(board: &Board, project: ProjectId, rows: &[ChatRow]) -> Option<CardLine> {
    board
        .cards
        .values()
        .find(|card| {
            card.project == project
                && card.state == CardState::Open
                && matches!(card.body, CardBody::Project { .. })
                && !rows
                    .iter()
                    .any(|row| row.card.as_ref().is_some_and(|line| line.card == card.id))
        })
        .map(|card| card_line(board, card))
}

#[derive(Clone, Debug, PartialEq)]
pub enum ChatAction {
    OpenThread(ThreadId),
    TryAgain(MessageId),
    SwitchModel,
    UseExample(SharedString),
    JumpToLatest,
}

pub type ChatHandler = Rc<dyn Fn(&ChatAction, &mut Window, &mut App)>;

fn emit(
    handler: &ChatHandler,
    action: ChatAction,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let handler = handler.clone();
    move |_, window, cx| handler(&action, window, cx)
}

/// How a card is drawn in full. Without one, cards are lines.
pub type CardElement = Rc<dyn Fn(CardId, &mut Window, &mut App) -> AnyElement>;

/// Everything the Chat page draws, as plain data.
pub struct ChatScene {
    pub project: SharedString,
    pub rows: Rc<Vec<ChatRow>>,
    pub list: ListState,
    pub composer: AnyView,
    pub not_ready: Option<NotReady>,
    pub project_card: Option<CardLine>,
    /// The thread open in the pane: its card is a line here, not drawn twice.
    pub beside: Option<ThreadId>,
    /// Something arrived below what the person is reading.
    pub unseen: bool,
    pub card_element: Option<CardElement>,
    pub on_action: ChatHandler,
}

fn card_line_element(line: &CardLine, handler: &ChatHandler, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    h_flex()
        .id(("studio-card-line", line.card.0 as usize))
        .debug_selector(|| "studio-card-line".into())
        .w_full()
        .px(px(10.))
        .py(px(6.))
        .gap(px(8.))
        .items_center()
        .rounded(px(8.))
        .bg(if line.open {
            moon.accent_agent_subtle
        } else {
            colors.panel_background
        })
        .text_size(rems_from_px(13_f32))
        .child(status_mark(
            ("studio-card-mark", line.card.0 as usize),
            if line.open {
                parts::Mark::NeedsYou
            } else {
                parts::Mark::Done
            },
            cx,
        ))
        .child(
            div()
                .flex_none()
                .text_color(moon.accent_human_text)
                .child(line.title.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(colors.text_muted)
                .child(line.text.clone()),
        )
        .when_some(line.thread, |this, thread| {
            this.cursor_pointer()
                .when(line.open, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .text_size(rems_from_px(12_f32))
                            .text_color(colors.text_muted)
                            .child(ui_text::text!("Open beside")),
                    )
                })
                .on_click(emit(handler, ChatAction::OpenThread(thread)))
        })
        .into_any_element()
}

fn thread_rows(row: &ChatRow, handler: &ChatHandler, cx: &App) -> Option<AnyElement> {
    if row.threads.is_empty() {
        return None;
    }
    let colors = cx.theme().colors();
    Some(
        v_flex()
            .w_full()
            .p(px(4.))
            .rounded(px(10.))
            .border_1()
            .border_color(colors.border)
            .bg(colors.panel_background)
            .children(row.threads.iter().map(|thread| {
                let id = thread.thread.0 as usize;
                let reason = thread.reason.clone();
                v_flex()
                    .id(("studio-thread-row", id))
                    .debug_selector(move || format!("studio-thread-row-{id}"))
                    .w_full()
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|style| style.bg(cx.theme().colors().element_hover))
                    .tooltip(Tooltip::text(reason))
                    .on_click(emit(handler, ChatAction::OpenThread(thread.thread)))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .child(status_mark(
                                ("studio-thread-mark", id),
                                thread.status.mark,
                                cx,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(rems_from_px(13_f32))
                                    .text_color(colors.text)
                                    .child(thread.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(rems_from_px(12_f32))
                                    .text_color(parts::status_color(&thread.status, cx))
                                    .child(thread.status.label.clone()),
                            ),
                    )
                    .when(thread.show_reason, |this| {
                        this.child(
                            div()
                                .debug_selector(|| "studio-route-reason".into())
                                .pl(px(20.))
                                .text_size(rems_from_px(12_f32))
                                .text_color(colors.text_muted)
                                .child(thread.reason.clone()),
                        )
                    })
            }))
            .into_any_element(),
    )
}

fn row_element(
    row: &ChatRow,
    beside: Option<ThreadId>,
    card_element: Option<&CardElement>,
    handler: &ChatHandler,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let card = row.card.as_ref().map(|line| match card_element {
        Some(element) if line.thread.is_none() || line.thread != beside => {
            element(line.card, window, cx)
        }
        _ => card_line_element(line, handler, cx),
    });
    let colors = cx.theme().colors();
    let message = row.message.0 as usize;
    let body = message_block(row.from, row.text.clone(), &row.attachments, cx);
    v_flex()
        .w_full()
        .items_center()
        .py(px(8.))
        .child(
            v_flex()
                .debug_selector(move || format!("studio-message-{message}"))
                .w_full()
                .max_w(px(COLUMN_WIDTH))
                .px(px(16.))
                .gap(px(8.))
                .child(body)
                .when(row.state == MessageState::Pending, |this| {
                    this.child(
                        div()
                            .debug_selector(|| "studio-reading".into())
                            .text_size(rems_from_px(12_f32))
                            .text_color(colors.text_placeholder)
                            .child(ui_text::text!("Reading your message")),
                    )
                })
                .when(row.state == MessageState::Failed, |this| {
                    this.child(
                        h_flex()
                            .debug_selector(|| "studio-failed".into())
                            .gap(px(8.))
                            .items_center()
                            .child(
                                div()
                                    .text_size(rems_from_px(12_f32))
                                    .text_color(cx.theme().status().error)
                                    .child(ui_text::text!("Main Agent could not read this.")),
                            )
                            .child(
                                Button::new(
                                    ("studio-try-again", message),
                                    ui_text::text!("Try again"),
                                )
                                .label_size(LabelSize::Small)
                                .on_click(emit(handler, ChatAction::TryAgain(row.message))),
                            )
                            .child(
                                Button::new(
                                    ("studio-switch-model", message),
                                    ui_text::text!("Switch model"),
                                )
                                .label_size(LabelSize::Small)
                                .on_click(emit(handler, ChatAction::SwitchModel)),
                            ),
                    )
                })
                .children(thread_rows(row, handler, cx))
                .children(card),
        )
        .into_any_element()
}

fn not_ready_block(not_ready: &NotReady, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let on_click = not_ready.on_click.clone();
    h_flex()
        .debug_selector(|| "studio-not-ready".into())
        .w_full()
        .p(px(12.))
        .gap(px(12.))
        .items_center()
        .justify_between()
        .rounded(px(10.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_background)
        .child(
            div()
                .min_w_0()
                .text_size(rems_from_px(13_f32))
                .text_color(colors.text)
                .child(not_ready.sentence.clone()),
        )
        .child(
            Button::new("studio-not-ready-button", not_ready.button.clone())
                .style(ButtonStyle::Filled)
                .on_click(move |_, window, cx| on_click(window, cx)),
        )
        .into_any_element()
}

fn empty_heading(project: &SharedString, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    v_flex()
        .debug_selector(|| "studio-empty".into())
        .items_center()
        .gap(px(8.))
        .text_center()
        .child(
            Icon::new(IconName::Moon)
                .size(IconSize::Medium)
                .color(Color::Muted),
        )
        .child(
            div()
                .text_size(rems_from_px(24_f32))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text)
                .child(ui_text::text!(
                    "What should {project} do first?",
                    project = project.to_string()
                )),
        )
        .child(
            div()
                .max_w(px(400.))
                .text_size(rems_from_px(13_f32))
                .text_color(colors.text_muted)
                .child(ui_text::text!(
                    "Write one thing or a whole list. Main Agent runs the Studios and comes back \
                     when it needs you."
                )),
        )
        .into_any_element()
}

pub fn render_chat(scene: ChatScene, window: &mut Window, cx: &mut App) -> AnyElement {
    let ChatScene {
        project,
        rows,
        list: list_state,
        composer,
        not_ready,
        project_card,
        beside,
        unseen,
        card_element,
        on_action,
    } = scene;
    let project_card = project_card.map(|line| match &card_element {
        Some(element) => element(line.card, window, cx),
        None => card_line_element(&line, &on_action, cx),
    });
    let not_ready = not_ready.map(|not_ready| not_ready_block(&not_ready, cx));
    let ready = not_ready.is_none() && project_card.is_none();
    let above_composer = v_flex()
        .w_full()
        .gap(px(8.))
        .children(not_ready)
        .children(project_card);

    if rows.is_empty() {
        return v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(EMPTY_WIDTH))
                    .px(px(16.))
                    .gap(px(16.))
                    .when(ready, |this| this.child(empty_heading(&project, cx)))
                    .child(above_composer)
                    .child(composer)
                    .when(ready, |this| {
                        this.child(v_flex().w_full().gap(px(6.)).children(
                            examples().into_iter().enumerate().map(|(index, example)| {
                                div()
                                    .debug_selector(move || format!("studio-example-{index}"))
                                    .child(
                                        Button::new(("studio-example", index), example.clone())
                                            .full_width()
                                            .style(ButtonStyle::Outlined)
                                            .label_size(LabelSize::Small)
                                            .on_click(emit(
                                                &on_action,
                                                ChatAction::UseExample(example),
                                            )),
                                    )
                            }),
                        ))
                    }),
            )
            .into_any_element();
    }

    let handler = on_action.clone();
    let messages = list(list_state, move |index, window, cx| match rows.get(index) {
        Some(row) => row_element(row, beside, card_element.as_ref(), &handler, window, cx),
        None => gpui::Empty.into_any_element(),
    })
    .size_full();
    v_flex()
        .size_full()
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(messages)
                .when(unseen, |this| {
                    this.child(
                        h_flex()
                            .absolute()
                            .bottom(px(8.))
                            .w_full()
                            .justify_center()
                            .child(
                                div()
                                    .debug_selector(|| "studio-jump".into())
                                    .rounded(px(8.))
                                    .bg(cx.theme().colors().elevated_surface_background)
                                    .child(
                                        Button::new(
                                            "studio-jump-to-latest",
                                            ui_text::text!("Latest messages"),
                                        )
                                        .style(ButtonStyle::Outlined)
                                        .label_size(LabelSize::Small)
                                        .start_icon(
                                            Icon::new(IconName::ArrowDown).size(IconSize::XSmall),
                                        )
                                        .on_click(emit(&on_action, ChatAction::JumpToLatest)),
                                    ),
                            ),
                    )
                }),
        )
        .child(
            v_flex().w_full().items_center().pb(px(16.)).child(
                v_flex()
                    .w_full()
                    .max_w(px(COLUMN_WIDTH))
                    .px(px(16.))
                    .gap(px(8.))
                    .child(above_composer)
                    .child(composer),
            ),
        )
        .into_any_element()
}

pub enum ChatEvent {
    OpenThread(ThreadId),
    OpenMainAgentSetup,
}

/// The Chat page of one window.
pub struct ChatView {
    engine: Entity<StudioEngine>,
    composer: Entity<Composer>,
    card: Option<CardContent>,
    project: Option<ProjectId>,
    beside: Option<ThreadId>,
    rows: Rc<Vec<ChatRow>>,
    list: ListState,
    unseen: bool,
    not_ready: Option<NotReady>,
    /// Set by tests and pictures so that days and minutes do not move.
    now: Option<Millis>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ChatEvent> for ChatView {}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl ChatView {
    pub fn new(
        engine: Entity<StudioEngine>,
        directory: PathBuf,
        card: Option<CardContent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| Composer::new(placeholder(), directory, window, cx));
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        let this: WeakEntity<Self> = cx.entity().downgrade();
        list.set_scroll_handler(move |_, window, cx| {
            let this = this.clone();
            // The list is borrowed while it reports the scroll.
            window.defer(cx, move |_, cx| {
                this.update(cx, |this, cx| {
                    if this.list.is_following_tail() && this.unseen {
                        this.unseen = false;
                        cx.notify();
                    }
                })
                .log_err();
            });
        });
        let subscriptions = vec![
            cx.observe(&engine, |this, _, cx| this.refresh(cx)),
            cx.subscribe_in(&composer, window, Self::composer_event),
        ];
        Self {
            engine,
            composer,
            card,
            project: None,
            beside: None,
            rows: Rc::default(),
            list,
            unseen: false,
            not_ready: None,
            now: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn composer(&self) -> &Entity<Composer> {
        &self.composer
    }

    pub fn set_project(
        &mut self,
        project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project = project;
        self.beside = None;
        self.rows = Rc::default();
        self.list.reset(0);
        self.list.set_follow_mode(FollowMode::Tail);
        self.unseen = false;
        let key = project.map(|project| DraftKey {
            project,
            thread: None,
        });
        self.composer
            .update(cx, |composer, cx| composer.set_key(key, window, cx));
        self.refresh(cx);
    }

    pub fn set_beside(&mut self, thread: Option<ThreadId>, cx: &mut Context<Self>) {
        if self.beside != thread {
            self.beside = thread;
            self.list.remeasure_items(0..self.rows.len());
            cx.notify();
        }
    }

    pub fn set_not_ready(&mut self, not_ready: Option<NotReady>, cx: &mut Context<Self>) {
        self.not_ready = not_ready;
        cx.notify();
    }

    pub fn set_now(&mut self, now: Millis, cx: &mut Context<Self>) {
        self.now = Some(now);
        self.refresh(cx);
    }

    pub(crate) fn now(&self) -> Millis {
        self.now
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
    }

    /// Takes the board's messages, leaving the rows the person is looking at where they are.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.read(cx);
        let models = engine.setup().main_agent.models.clone();
        let rows = self
            .project
            .map(|project| chat_rows(engine.board(), project, self.now()))
            .unwrap_or_default();
        self.composer
            .update(cx, |composer, cx| composer.set_models(models, cx));
        self.set_rows(rows, cx);
    }

    fn set_rows(&mut self, rows: Vec<ChatRow>, cx: &mut Context<Self>) {
        if *self.rows != rows {
            // The board keeps only the latest messages, so a new one can push the oldest out.
            // Removing those on their own keeps the person's place.
            let dropped = rows
                .first()
                .and_then(|first| {
                    self.rows
                        .iter()
                        .position(|old| old.message == first.message)
                })
                .unwrap_or(0);
            self.list.splice(0..dropped, 0);
            let before = &self.rows[dropped..];
            let kept = before
                .iter()
                .zip(&rows)
                .take_while(|(old, new)| old.message == new.message)
                .count();
            for (index, (old, new)) in before.iter().zip(&rows).take(kept).enumerate() {
                if old != new {
                    self.list.remeasure_items(index..index + 1);
                }
            }
            if kept < before.len() || kept < rows.len() {
                if rows.len() > kept && !before.is_empty() && !self.list.is_following_tail() {
                    self.unseen = true;
                }
                self.list.splice(kept..before.len(), rows.len() - kept);
            }
            self.rows = Rc::new(rows);
        }
        cx.notify();
    }

    fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.list.set_follow_mode(FollowMode::Tail);
        self.unseen = false;
        cx.notify();
    }

    fn send_command(&mut self, command: Command, cx: &mut Context<Self>) {
        self.engine
            .update(cx, |engine, cx| engine.send(command, cx));
    }

    fn composer_event(
        &mut self,
        _: &Entity<Composer>,
        event: &ComposerEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ComposerEvent::Send { text, attachments } => {
                if let Some(command) = self.message_command(text.clone(), attachments.clone()) {
                    self.send_command(command, cx);
                    // Whoever writes wants to see the answer.
                    self.jump_to_latest(cx);
                }
            }
            ComposerEvent::ChooseModel(choice) => {
                let command = self.model_command(choice, cx);
                if let Some(command) = command {
                    self.send_command(command, cx);
                }
            }
            ComposerEvent::OpenMainAgentSetup => cx.emit(ChatEvent::OpenMainAgentSetup),
        }
    }

    fn message_command(&self, text: String, attachments: Vec<PathBuf>) -> Option<Command> {
        Some(Command::SendMessage {
            project: self.project?,
            thread: None,
            beside: self.beside,
            text,
            attachments,
        })
    }

    /// Puts the chosen model first; the others stay as the ones to fall back to.
    fn model_command(&self, choice: &ModelChoice, cx: &App) -> Option<Command> {
        let mut models = self.engine.read(cx).setup().main_agent.models.clone();
        models.retain(|model| model != choice);
        models.insert(0, choice.clone());
        Some(Command::SetField {
            field: "/main_agent/models".into(),
            value: Some(serde_json::to_value(models).log_err()?),
        })
    }

    fn handle(&mut self, action: &ChatAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            ChatAction::OpenThread(thread) => cx.emit(ChatEvent::OpenThread(*thread)),
            ChatAction::TryAgain(message) => {
                self.send_command(Command::TryMessageAgain(*message), cx)
            }
            ChatAction::SwitchModel => {
                let menu = self.composer.read(cx).model_menu.clone();
                menu.show(window, cx);
            }
            ChatAction::UseExample(example) => {
                self.composer.update(cx, |composer, cx| {
                    composer.set_text(example, window, cx);
                });
                window.focus(&self.composer.focus_handle(cx), cx);
            }
            ChatAction::JumpToLatest => self.jump_to_latest(cx),
        }
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let board = self.engine.read(cx).board();
        let project = self
            .project
            .and_then(|project| board.projects.get(&project));
        let project_card = self
            .project
            .and_then(|project| project_card(board, project, &self.rows));
        let engine = self.engine.clone();
        let card_element = self.card.clone().map(|card| -> CardElement {
            Rc::new(move |id, window, cx| card(id, &engine, window, cx))
        });
        let this = cx.entity().downgrade();
        let scene = ChatScene {
            project: project.map(project_name).unwrap_or_default(),
            rows: self.rows.clone(),
            list: self.list.clone(),
            composer: self.composer.clone().into(),
            not_ready: self.not_ready.clone(),
            project_card,
            beside: self.beside,
            unseen: self.unseen,
            card_element,
            on_action: Rc::new(move |action, window, cx| {
                this.update(cx, |this, cx| this.handle(action, window, cx))
                    .log_err();
            }),
        };
        render_chat(scene, window, cx)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        cell::RefCell,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use gpui::{
        Modifiers, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext, point, size,
    };
    use settings::{KeymapFile, SettingsStore};

    use super::*;
    use crate::{
        layer::{PaneTarget, Slots, StudioLayer, words_of},
        parts::{Mark, session_rows},
        sample,
        sidebar::groups,
    };

    pub(crate) fn init(name: &str, cx: &mut TestAppContext) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("studio-test-{}-{name}", std::process::id()));
        if directory.exists() {
            std::fs::remove_dir_all(&directory).expect("the old test directory goes");
        }
        std::fs::create_dir_all(&directory).expect("a test directory");
        cx.update(|cx| {
            // A test that opens several windows sets the app up once.
            if cx.has_global::<SettingsStore>() {
                return;
            }
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            // The keys Moon ships, so that Enter and Shift+Enter mean what they mean there.
            let bindings =
                KeymapFile::load_asset_allow_partial_failure("keymaps/default-linux.json", cx)
                    .expect("the default keymap loads");
            cx.bind_keys(bindings);
        });
        directory
    }

    fn open(
        board: Board,
        cx: &mut TestAppContext,
    ) -> (Entity<StudioLayer>, &mut VisualTestContext) {
        open_with(board, Slots::default(), cx)
    }

    fn open_with(
        board: Board,
        slots: Slots,
        cx: &mut TestAppContext,
    ) -> (Entity<StudioLayer>, &mut VisualTestContext) {
        // Every window gets its own drafts.
        static WINDOWS: AtomicUsize = AtomicUsize::new(0);
        let number = WINDOWS.fetch_add(1, Ordering::Relaxed);
        let directory = init(&format!("w{number}"), cx);
        let engine = cx.update(|cx| StudioEngine::from_board(board, sample::setup(), cx));
        let (layer, cx) =
            cx.add_window_view(|window, cx| StudioLayer::new(engine, directory, slots, window, cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.update(|window, cx| {
            window.activate_window();
            layer.update(cx, |layer, cx| {
                layer.set_now(sample::NOW, cx);
                layer.set_project(Some(sample::PROJECT), window, cx);
                window.focus(&layer.focus_handle(cx), cx);
            });
        });
        cx.run_until_parked();
        (layer, cx)
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not on screen"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn composer_of(layer: &Entity<StudioLayer>, cx: &mut VisualTestContext) -> Entity<Composer> {
        layer.read_with(cx, |layer, cx| layer.chat().read(cx).composer().clone())
    }

    /// What a field sends: the text and the number of files with it.
    pub(crate) fn sent_by(
        composer: &Entity<Composer>,
        cx: &mut VisualTestContext,
    ) -> Rc<RefCell<Vec<(String, usize)>>> {
        let sent = Rc::new(RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let sent = sent.clone();
            cx.subscribe(composer, move |_, event: &ComposerEvent, _| {
                if let ComposerEvent::Send { text, attachments } = event {
                    sent.borrow_mut().push((text.clone(), attachments.len()));
                }
            })
            .detach();
        });
        sent
    }

    pub(crate) fn text(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> String {
        composer.read_with(cx, |composer, cx| composer.text(cx))
    }

    #[gpui::test]
    fn chat_draws_every_state_of_scr_01_and_scr_02(cx: &mut TestAppContext) {
        for (board, expected, hidden) in [
            (
                sample::empty(),
                vec!["studio-empty", "studio-example-2", "studio-composer"],
                vec!["studio-needs-you", "studio-working"],
            ),
            (
                sample::sent(),
                vec!["studio-working", "studio-thread-row-5", "studio-message-1"],
                vec!["studio-needs-you", "studio-empty", "studio-pane"],
            ),
            (
                sample::question(),
                vec!["studio-needs-you", "studio-working", "studio-card-line"],
                vec!["studio-reading", "studio-failed"],
            ),
            (
                sample::ready(),
                vec!["studio-needs-you", "studio-card-line"],
                vec!["studio-empty"],
            ),
            (
                sample::stuck(),
                vec!["studio-needs-you", "studio-working", "studio-card-line"],
                vec!["studio-empty"],
            ),
        ] {
            let (_, cx) = open(board, cx);
            let always = ["studio-sidebar", "studio-page-studios", "studio-composer"];
            for selector in always.into_iter().chain(expected) {
                assert!(cx.debug_bounds(selector).is_some(), "{selector}");
            }
            for selector in hidden {
                assert!(cx.debug_bounds(selector).is_none(), "{selector}");
            }
        }
    }

    #[gpui::test]
    fn chat_sidebar_counts_what_needs_you_and_what_works(_: &mut TestAppContext) {
        let names = |rows: &[crate::sidebar::SidebarThread]| {
            rows.iter()
                .map(|row| format!("{}: {}", row.name, row.status.label))
                .collect::<Vec<_>>()
        };
        let (needs_you, working) = groups(&sample::question(), sample::PROJECT, sample::NOW);
        assert_eq!(
            names(&needs_you),
            [
                "Monthly invoices: Has a question",
                "Long timer reminder: Ready to merge"
            ]
        );
        assert_eq!(
            names(&working),
            [
                "Monthly totals: UI/UX Design, 2 of 5",
                "Import from calendar: Research, 1 of 7"
            ]
        );
        let (needs_you, working) = groups(&sample::stuck(), sample::PROJECT, sample::NOW);
        assert_eq!(names(&needs_you), ["Monthly totals: Stuck"]);
        assert_eq!(working[0].status.label, "Build, 4 of 6");
        assert_eq!(working[0].status.mark, Mark::Working { step: 4, total: 6 });
    }

    #[gpui::test]
    fn chat_pane_sits_beside_at_1280_and_lies_over_when_narrower(cx: &mut TestAppContext) {
        let (_, cx) = open(sample::sent(), cx);
        click("studio-sidebar-thread-3", cx);
        for (width, over) in [(1440., false), (1280., false), (1100., true)] {
            cx.simulate_resize(size(px(width), px(800.)));
            cx.run_until_parked();
            let pane = cx.debug_bounds("studio-pane").expect("the pane");
            let message = cx.debug_bounds("studio-message-1").expect("the chat");
            assert_eq!(message.right() > pane.left(), over, "at {width}");
        }
    }

    // Covers: E-06
    #[gpui::test]
    fn fr_chat_01_ac2_a_message_says_whether_it_is_being_read(cx: &mut TestAppContext) {
        for (state, shown, hidden) in [
            (MessageState::Pending, "studio-reading", "studio-failed"),
            (MessageState::Failed, "studio-failed", "studio-reading"),
        ] {
            let mut board = sample::empty();
            let id = sample::message(&mut board, MessageFrom::Person, "Add invoices");
            board.messages.entry(id).and_modify(|it| it.state = state);
            let (layer, cx) = open(board, cx);
            assert!(cx.debug_bounds("studio-message-1").is_some());
            assert!(cx.debug_bounds(hidden).is_none(), "{hidden}");
            let line = cx.debug_bounds(shown).expect(shown);
            if state != MessageState::Failed {
                continue;
            }
            // "Switch model" opens the models of the field. The line is searched for it.
            let composer = composer_of(&layer, cx);
            let menu = composer.read_with(cx, |composer, _| composer.model_menu.clone());
            let mut at = point(line.left(), line.center().y);
            while at.x < line.right() && !menu.is_deployed() {
                cx.simulate_click(at, Modifiers::none());
                cx.run_until_parked();
                at.x += px(16.);
            }
            assert!(menu.is_deployed(), "no model to switch to");
            assert_eq!(layer.read_with(cx, |layer, _| layer.pane()), None);
        }
    }

    #[gpui::test]
    fn fr_chat_01_ac3_a_second_message_goes_out_while_the_first_is_read(cx: &mut TestAppContext) {
        let mut board = sample::empty();
        let id = sample::message(&mut board, MessageFrom::Person, "Add invoices");
        let pending = |it: &mut Message| it.state = MessageState::Pending;
        board.messages.entry(id).and_modify(pending);
        let (layer, cx) = open(board, cx);
        let composer = composer_of(&layer, cx);
        let sent = sent_by(&composer, cx);
        for text in ["and totals", "and a reminder"] {
            cx.simulate_input(text);
            cx.simulate_keystrokes("enter");
        }
        let expected = ["and totals", "and a reminder"].map(|text| (text.to_string(), 0));
        assert_eq!(*sent.borrow(), expected);
    }

    #[gpui::test]
    fn fr_chat_02_a_row_opens_its_thread_and_messages_say_so(cx: &mut TestAppContext) {
        let (layer, cx) = open(sample::sent(), cx);
        let chat = layer.read_with(cx, |layer, _| layer.chat().clone());
        let beside = |cx: &mut VisualTestContext| {
            chat.read_with(cx, |chat, _| {
                match chat.message_command("add the hourly rate".into(), Vec::new()) {
                    Some(Command::SendMessage { thread, beside, .. }) => (thread, beside),
                    other => panic!("not a message: {other:?}"),
                }
            })
        };
        assert_eq!(beside(cx), (None, None));
        click("studio-thread-row-3", cx);
        layer.read_with(cx, |layer, _| {
            assert_eq!(layer.pane(), Some(PaneTarget::Thread(sample::INVOICES)));
        });
        assert_eq!(beside(cx), (None, Some(sample::INVOICES)));
    }

    #[gpui::test]
    fn fr_chat_05_chosen_model_goes_first_and_the_others_stay(cx: &mut TestAppContext) {
        let (layer, cx) = open(sample::empty(), cx);
        let chosen = sample::setup().main_agent.models[1].clone();
        let command = layer.read_with(cx, |layer, cx| {
            layer.chat().read(cx).model_command(&chosen, cx)
        });
        let Some(Command::SetField { field, value }) = command else {
            panic!("no change");
        };
        assert_eq!(field, "/main_agent/models");
        let models: Vec<ModelChoice> =
            serde_json::from_value(value.expect("a value")).expect("models");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0], chosen);
    }

    #[gpui::test]
    fn fr_chat_06_ac1_thread_rows_follow_the_board(_: &mut TestAppContext) {
        let mut board = sample::sent();
        let status = |board: &Board| {
            let rows = chat_rows(board, sample::PROJECT, sample::NOW);
            rows[1].threads[2].status.label.clone()
        };
        assert_eq!(status(&board), "Plan, 1 of 6");
        let done = |it: &mut Thread| it.state = ThreadState::Done { at: sample::NOW };
        board.threads.entry(sample::INVOICES).and_modify(done);
        assert_eq!(status(&board), "Done today");
        let rows = chat_rows(&board, sample::PROJECT, sample::NOW);
        assert_eq!(rows[1].threads[4].status.label, "Saved today");
    }

    #[gpui::test]
    fn fr_chat_06_ac2_what_is_said_in_a_thread_stays_out_of_the_chat(_: &mut TestAppContext) {
        let mut board = sample::sent();
        let before = chat_rows(&board, sample::PROJECT, sample::NOW).len();
        let id = sample::message(&mut board, MessageFrom::Moon, "Your uncommitted changes.");
        let typed_there = |it: &mut Message| it.thread = Some(sample::INVOICES);
        board.messages.entry(id).and_modify(typed_there);
        assert_eq!(
            chat_rows(&board, sample::PROJECT, sample::NOW).len(),
            before
        );
    }

    #[gpui::test]
    fn fr_chat_09_ac1_an_example_fills_the_field_and_sends_nothing(cx: &mut TestAppContext) {
        let (layer, cx) = open(sample::empty(), cx);
        let composer = composer_of(&layer, cx);
        let sent = sent_by(&composer, cx);
        click("studio-example-1", cx);
        assert_eq!(text(&composer, cx), examples()[1].as_ref());
        assert!(sent.borrow().is_empty());
        cx.simulate_keystrokes("enter");
        assert_eq!(*sent.borrow(), [(examples()[1].to_string(), 0)]);
    }

    #[gpui::test]
    fn fr_chat_09_ac2_what_is_missing_takes_the_place_of_the_examples(cx: &mut TestAppContext) {
        let (layer, cx) = open(sample::empty(), cx);
        let chat = layer.read_with(cx, |layer, _| layer.chat().clone());
        chat.update(cx, |chat, cx| {
            let not_ready = NotReady {
                sentence: "No agent CLI is signed in.".into(),
                button: "Set up".into(),
                on_click: Rc::new(|_, _| {}),
            };
            chat.set_not_ready(Some(not_ready), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("studio-not-ready").is_some());
        assert!(cx.debug_bounds("studio-empty").is_none());
        assert!(cx.debug_bounds("studio-example-0").is_none());
        assert!(cx.debug_bounds("studio-composer").is_some());
    }

    #[gpui::test]
    fn chat_scrolled_up_stays_and_offers_the_latest(cx: &mut TestAppContext) {
        let mut board = sample::empty();
        for index in 0..60 {
            sample::message(&mut board, MessageFrom::Person, &format!("Message {index}"));
        }
        let (layer, cx) = open(board.clone(), cx);
        let chat = layer.read_with(cx, |layer, _| layer.chat().clone());
        // Only what is near the screen is built.
        assert!(cx.debug_bounds("studio-message-60").is_some());
        assert!(cx.debug_bounds("studio-message-1").is_none());

        let position = cx
            .debug_bounds("studio-message-60")
            .expect("the last")
            .center();
        cx.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(800.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let top = chat.read_with(cx, |chat, _| chat.list.logical_scroll_top().item_ix);
        assert!(cx.debug_bounds("studio-jump").is_none());

        sample::message(&mut board, MessageFrom::MainAgent, "Done.");
        // As the engine does once a project has many messages: the oldest one leaves.
        board.messages.remove(&MessageId(1));
        let rows = chat_rows(&board, sample::PROJECT, sample::NOW);
        chat.update(cx, |chat, cx| chat.set_rows(rows, cx));
        cx.run_until_parked();
        assert_eq!(
            chat.read_with(cx, |chat, _| chat.list.logical_scroll_top().item_ix),
            top - 1,
            "the same message stays at the top"
        );
        click("studio-jump", cx);
        assert!(cx.debug_bounds("studio-message-61").is_some());
        assert!(cx.debug_bounds("studio-jump").is_none());
    }

    #[gpui::test]
    fn fr_route_01_ac1_a_single_new_thread_shows_its_reason(_: &mut TestAppContext) {
        let mut board = sample::sent();
        let reply = MessageId(2);
        let shown = |board: &Board| {
            chat_rows(board, sample::PROJECT, sample::NOW)[1]
                .threads
                .iter()
                .map(|thread| thread.show_reason)
                .collect::<Vec<_>>()
        };
        // Several threads: the reply itself says why.
        assert_eq!(shown(&board), [false; 5]);
        let message = board.messages.get_mut(&reply).expect("the reply");
        message.created_threads = vec![sample::INVOICES];
        message.text = "I started it.".into();
        assert_eq!(shown(&board), [true]);
        board.messages.get_mut(&reply).expect("the reply").text =
            "The request is clear, so it starts in Plan.".into();
        assert_eq!(shown(&board), [false]);
    }

    #[gpui::test]
    fn fr_ses_06_ac1_each_studio_of_the_route_has_a_row(_: &mut TestAppContext) {
        let board = sample::stuck();
        let thread = &board.threads[&sample::TOTALS];
        let rows = session_rows(&board, thread, sample::NOW, &|_| None);
        let told = rows
            .iter()
            .map(|row| {
                format!(
                    "{:?} {} {}",
                    row.studio,
                    row.file.clone().unwrap_or_default(),
                    row.trailing
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            told,
            [
                "Plan PRD.md 12 min",
                "UiUxDesign ux.md 20 min",
                "Build  16 min",
                "Test test-report.md Waits for you",
                "Release  "
            ]
        );
        assert_eq!(
            rows[0].summary.as_deref(),
            Some("2 requirements, each with a check")
        );
        let test = rows[3].detail.as_ref().expect("the session ran");
        assert_eq!(test.reads, "Reads your request, PRD.md, ux.md.");
        assert_eq!(test.lines[0].name, "QA");
        assert_eq!(test.lines[0].text, "Ran npm test: passed.");
        assert!(rows[4].detail.is_none());
    }

    #[gpui::test]
    fn fr_ses_06_ac2_a_session_opens_and_closes(cx: &mut TestAppContext) {
        let mut board = sample::stuck();
        for run in board.agent_runs.values_mut() {
            let long = "The amounts still stay the same. ".repeat(8);
            run.outcome
                .iter_mut()
                .for_each(|it| it.summary = long.clone());
        }
        let (_, cx) = open(board, cx);
        click("studio-sidebar-thread-2", cx);
        // The session that waits is open from the start.
        let detail = cx.debug_bounds("studio-session-detail").expect("open");
        // What an agent said is read in full, on as many rows as it takes.
        assert!(detail.size.height > px(150.), "{detail:?}");
        let head = point(detail.center().x, detail.top() - px(16.));
        cx.simulate_click(head, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("studio-session-detail").is_none());
    }

    #[gpui::test]
    fn fr_thr_01_ac1_a_thread_keeps_the_persons_words(_: &mut TestAppContext) {
        let board = sample::sent();
        // The reply created the thread; the words are in the message before it.
        let words = words_of(&board, sample::INVOICES).expect("the message");
        assert_eq!(words.from, MessageFrom::Person);
        assert!(words.text.contains("Make a PDF invoice per client"));
    }

    #[gpui::test]
    fn chat_card_of_the_thread_beside_is_one_line(cx: &mut TestAppContext) {
        let slots = Slots {
            card: Some(Rc::new(|_, _, _, _| {
                div()
                    .debug_selector(|| "whole-card".into())
                    .h(px(20.))
                    .into_any_element()
            })),
            pane: None,
        };
        let mut board = sample::question();
        board.cards.remove(&sample::READY);
        let (_, cx) = open_with(board, slots, cx);
        assert!(cx.debug_bounds("whole-card").is_some());
        click("studio-page-threads", cx);
        assert!(cx.debug_bounds("studio-message-1").is_none());
        click("studio-page-chat", cx);
        click("studio-sidebar-thread-3", cx);
        assert!(cx.debug_bounds("studio-card-line").is_some());
    }
}
