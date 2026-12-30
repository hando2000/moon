//! The Studio layer below the title bar (ADR-35).

use std::{collections::BTreeSet, path::PathBuf, rc::Rc, time::Duration};

use gpui::{
    AnyElement, AnyView, App, Context, Entity, FocusHandle, Focusable, IntoElement, Render,
    ScrollHandle, Subscription, Task, Window,
};
use moon_kernel::EffectScope;
use studio_core::{board::Board, model::*};
use studio_engine::engine::{Command, StudioEngine};
use ui::prelude::*;
use util::ResultExt as _;

use crate::{
    chat::{ChatEvent, ChatView, card_line},
    composer::{Composer, ComposerEvent, DraftKey},
    parts::{
        SessionAction, SessionHandler, main_agent_block, pane_header, person_block, section_label,
        session_row, session_rows, studio_file, studio_name, thread_status,
    },
    sidebar::{SIDEBAR_WIDTH, SidebarAction, SidebarScene, groups, render_sidebar},
};

/// Below this width the pane lies over the middle page instead of beside it.
const NARROW_WINDOW: f32 = 1280.;
const PANE_WIDTH: f32 = 590.;
/// How often durations such as "6 min" are drawn again.
const CLOCK: Duration = Duration::from_secs(30);

pub(crate) fn register(_effects: &mut EffectScope, _cx: &mut App) {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Chat,
    Threads,
    Artifacts,
    Studios,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneTarget {
    Thread(ThreadId),
    File {
        thread: ThreadId,
        file: ArtifactFile,
    },
    MainAgentSetup,
}

impl PaneTarget {
    pub fn thread(self) -> Option<ThreadId> {
        match self {
            Self::Thread(thread) | Self::File { thread, .. } => Some(thread),
            Self::MainAgentSetup => None,
        }
    }
}

pub type CardContent =
    Rc<dyn Fn(CardId, &Entity<StudioEngine>, &mut Window, &mut App) -> AnyElement>;
pub type PaneContent =
    Rc<dyn Fn(PaneTarget, &Entity<StudioEngine>, &mut Window, &mut App) -> AnyView>;

/// Where the screens of other modules are put into the layer. What is missing is drawn in its
/// shortest form.
#[derive(Clone, Default)]
pub struct Slots {
    /// A whole card in the chat or a thread.
    pub card: Option<CardContent>,
    /// The body of the pane. Built when a target is opened and kept while it stays open.
    pub pane: Option<PaneContent>,
}

/// The message that started a thread: the person's own words, if Moon knows them.
pub(crate) fn words_of(board: &Board, thread: ThreadId) -> Option<&Message> {
    let created = board
        .messages
        .values()
        .find(|message| message.created_threads.contains(&thread))?;
    if created.from == MessageFrom::Person {
        return Some(created);
    }
    board
        .messages
        .values()
        .filter(|message| {
            message.project == created.project
                && message.thread.is_none()
                && message.from == MessageFrom::Person
                && (message.at, message.id) < (created.at, created.id)
        })
        .max_by_key(|message| (message.at, message.id))
}

fn thread_placeholder(state: &ThreadState) -> SharedString {
    match state {
        ThreadState::Later { .. } => ui_text::text!("Add to the note"),
        ThreadState::Ready | ThreadState::Done { .. } => ui_text::text!("Ask for a change"),
        _ => ui_text::text!("Write to this thread"),
    }
}

/// Studio in one window: the sidebar, the page in the middle and the pane.
pub struct StudioLayer {
    engine: Entity<StudioEngine>,
    chat: Entity<ChatView>,
    thread_composer: Entity<Composer>,
    slots: Slots,
    project: Option<ProjectId>,
    page: Page,
    pane: Option<PaneTarget>,
    pane_view: Option<(PaneTarget, AnyView)>,
    pane_scroll: ScrollHandle,
    open_sessions: BTreeSet<StudioKind>,
    now: Option<Millis>,
    _subscriptions: Vec<Subscription>,
    _clock: Task<()>,
}

impl Focusable for StudioLayer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.chat.focus_handle(cx)
    }
}

impl StudioLayer {
    /// `directory` is where drafts and pasted images are kept.
    pub fn new(
        engine: Entity<StudioEngine>,
        directory: PathBuf,
        slots: Slots,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let chat = cx.new(|cx| {
            ChatView::new(
                engine.clone(),
                directory.clone(),
                slots.card.clone(),
                window,
                cx,
            )
        });
        let thread_composer = cx.new(|cx| {
            let placeholder = ui_text::text!("Write to this thread");
            Composer::new(placeholder, directory, window, cx)
        });
        let subscriptions = vec![
            cx.observe_in(&engine, window, |this, _, window, cx| {
                this.update_thread_composer(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(
                &chat,
                window,
                |this, _, event: &ChatEvent, window, cx| match event {
                    ChatEvent::OpenThread(thread) => {
                        this.open_pane(PaneTarget::Thread(*thread), window, cx)
                    }
                    ChatEvent::OpenMainAgentSetup => {
                        this.open_pane(PaneTarget::MainAgentSetup, window, cx)
                    }
                },
            ),
            cx.subscribe(&thread_composer, |this, _, event: &ComposerEvent, cx| {
                if let ComposerEvent::Send { text, attachments } = event {
                    let thread = this.pane.and_then(PaneTarget::thread);
                    if let (Some(project), Some(thread)) = (this.project, thread) {
                        let command = Command::SendMessage {
                            project,
                            thread: Some(thread),
                            beside: Some(thread),
                            text: text.clone(),
                            attachments: attachments.clone(),
                        };
                        this.engine
                            .update(cx, |engine, cx| engine.send(command, cx));
                    }
                }
            }),
        ];
        let clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CLOCK).await;
                let drawn = this.update(cx, |this, cx| {
                    this.chat.update(cx, |chat, cx| chat.refresh(cx));
                    cx.notify();
                });
                if drawn.is_err() {
                    break;
                }
            }
        });
        Self {
            engine,
            chat,
            thread_composer,
            slots,
            project: None,
            page: Page::Chat,
            pane: None,
            pane_view: None,
            pane_scroll: ScrollHandle::new(),
            open_sessions: BTreeSet::new(),
            now: None,
            _subscriptions: subscriptions,
            _clock: clock,
        }
    }

    pub fn chat(&self) -> &Entity<ChatView> {
        &self.chat
    }

    pub fn thread_composer(&self) -> &Entity<Composer> {
        &self.thread_composer
    }

    pub fn page(&self) -> Page {
        self.page
    }

    pub fn pane(&self) -> Option<PaneTarget> {
        self.pane
    }

    pub fn set_project(
        &mut self,
        project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project == project {
            return;
        }
        self.close_pane(window, cx);
        self.project = project;
        self.chat
            .update(cx, |chat, cx| chat.set_project(project, window, cx));
        cx.notify();
    }

    /// Fixes the time, so that tests and pictures do not change from minute to minute.
    pub fn set_now(&mut self, now: Millis, cx: &mut Context<Self>) {
        self.now = Some(now);
        self.chat.update(cx, |chat, cx| chat.set_now(now, cx));
        cx.notify();
    }

    fn now(&self) -> Millis {
        self.now
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
    }

    pub fn show_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    pub fn open_pane(&mut self, target: PaneTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane == Some(target) {
            return;
        }
        self.pane = Some(target);
        self.pane_view = None;
        self.pane_scroll = ScrollHandle::new();
        self.open_sessions.clear();
        if let Some(thread) = target.thread() {
            // What needs a look is open: the session that runs or waits.
            let board = self.engine.read(cx).board();
            self.open_sessions = board
                .sessions
                .values()
                .filter(|session| {
                    session.thread == thread
                        && matches!(
                            session.state,
                            SessionState::Running | SessionState::NeedsYou
                        )
                })
                .map(|session| session.studio)
                .collect();
        }
        self.update_thread_composer(window, cx);
        self.chat
            .update(cx, |chat, cx| chat.set_beside(target.thread(), cx));
        cx.notify();
    }

    pub fn close_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.take().is_none() {
            return;
        }
        self.pane_view = None;
        self.update_thread_composer(window, cx);
        self.chat.update(cx, |chat, cx| chat.set_beside(None, cx));
        window.focus(&self.chat.focus_handle(cx), cx);
        cx.notify();
    }

    fn update_thread_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let thread = match self.pane {
            Some(PaneTarget::Thread(thread)) => Some(thread),
            _ => None,
        };
        let placeholder = thread
            .and_then(|thread| self.engine.read(cx).board().threads.get(&thread))
            .map(|thread| thread_placeholder(&thread.state));
        let key = self.project.zip(thread).map(|(project, thread)| DraftKey {
            project,
            thread: Some(thread),
        });
        self.thread_composer.update(cx, |composer, cx| {
            composer.set_key(key, window, cx);
            if let Some(placeholder) = placeholder {
                composer.set_placeholder(&placeholder, window, cx);
            }
        });
    }

    fn session_action(
        &mut self,
        thread: ThreadId,
        studio: StudioKind,
        action: SessionAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SessionAction::Toggle => {
                if !self.open_sessions.remove(&studio) {
                    self.open_sessions.insert(studio);
                }
                cx.notify();
            }
            SessionAction::OpenFile => {
                if let Some(file) = studio_file(studio) {
                    self.open_pane(PaneTarget::File { thread, file }, window, cx);
                }
            }
            SessionAction::OpenSetup => {
                self.close_pane(window, cx);
                self.show_page(Page::Studios, cx);
            }
        }
    }

    fn thread_body(&self, thread: &Thread, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let engine = self.engine.clone();
        let board = engine.read(cx).board();
        let now = self.now();
        let words = words_of(board, thread.id).map(|message| SharedString::from(&message.text));
        let said: Vec<(MessageFrom, SharedString)> = board
            .messages
            .values()
            .filter(|message| message.thread == Some(thread.id))
            .map(|message| (message.from, message.text.clone().into()))
            .collect();
        let card = board
            .cards
            .values()
            .find(|card| card.state == CardState::Open && card.thread == Some(thread.id))
            .map(|card| card_line(board, card));
        let rows = session_rows(board, thread, now, &|run| {
            self.engine
                .read(cx)
                .doing(run)
                .map(|doing| doing.to_string().into())
        });
        let skipped: Vec<SharedString> = thread
            .left_out
            .iter()
            .map(|left| {
                ui_text::text!(
                    "Skipped: {studio}, {reason}.",
                    studio = studio_name(left.studio),
                    reason = left.reason
                )
            })
            .collect();
        let reason = SharedString::from(&thread.route_reason);

        let card = card.map(|line| match &self.slots.card {
            Some(element) => element(line.card, &engine, window, cx),
            None => div()
                .debug_selector(|| "studio-pane-card".into())
                .p(px(12.))
                .rounded(px(10.))
                .bg(cx.theme().moon().accent_agent_subtle)
                .text_size(rems_from_px(13_f32))
                .child(line.text)
                .into_any_element(),
        });
        let this = cx.entity().downgrade();
        let thread_id = thread.id;
        let handler: SessionHandler = Rc::new(move |studio, action, window, cx| {
            this.update(cx, |this, cx| {
                this.session_action(thread_id, studio, action, window, cx)
            })
            .log_err();
        });
        let sessions: Vec<AnyElement> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let open = self.open_sessions.contains(&row.studio);
                let element = session_row(row, open, &handler, cx);
                div()
                    .w_full()
                    .when(index > 0, |this| {
                        this.border_t_1()
                            .border_color(cx.theme().colors().border_variant)
                    })
                    .child(element)
                    .into_any_element()
            })
            .collect();
        let colors = cx.theme().colors();
        v_flex()
            .w_full()
            .p(px(16.))
            .gap(px(16.))
            .children(words.map(|words| person_block(words, &[], cx)))
            .child(main_agent_block(reason, cx))
            .children(card)
            .children(said.into_iter().map(|(from, text)| {
                match from {
                    MessageFrom::Person => person_block(text, &[], cx),
                    MessageFrom::MainAgent => main_agent_block(text, cx),
                    MessageFrom::Moon => div()
                        .text_size(rems_from_px(13_f32))
                        .text_color(colors.text_muted)
                        .child(text),
                }
            }))
            .when(!sessions.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap(px(6.))
                        .child(section_label(ui_text::text!("Sessions"), cx))
                        .child(
                            v_flex()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.panel_background)
                                .children(sessions),
                        )
                        .children(skipped.into_iter().map(|line| {
                            div()
                                .text_size(rems_from_px(12_f32))
                                .text_color(colors.text_placeholder)
                                .child(line)
                        })),
                )
            })
    }

    fn render_pane(
        &mut self,
        target: PaneTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let engine = self.engine.clone();
        let thread = target
            .thread()
            .and_then(|thread| engine.read(cx).board().threads.get(&thread))
            .cloned();
        let status = thread
            .as_ref()
            .map(|thread| thread_status(engine.read(cx).board(), thread, self.now()));
        let title = match (&thread, target) {
            (_, PaneTarget::MainAgentSetup) => ui_text::text!("Main Agent setup"),
            (_, PaneTarget::File { file, .. }) => file.file_name().into(),
            (Some(thread), _) => thread.name.clone().into(),
            (None, _) => ui_text::text!("This thread is gone"),
        };
        let this = cx.entity().downgrade();
        let header = pane_header(
            title,
            thread.as_ref().map(|thread| thread.number),
            status.as_ref(),
            Rc::new(move |_, window, cx| {
                this.update(cx, |this, cx| this.close_pane(window, cx))
                    .log_err();
            }),
            cx,
        );
        if let Some(build) = &self.slots.pane
            && self
                .pane_view
                .as_ref()
                .is_none_or(|(built, _)| *built != target)
        {
            self.pane_view = Some((target, build(target, &engine, window, cx)));
        }
        let body = match (&self.pane_view, &thread) {
            (Some((_, view)), _) => div().size_full().child(view.clone()).into_any_element(),
            (None, Some(thread)) if matches!(target, PaneTarget::Thread(_)) => div()
                .id("studio-pane-scroll")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.pane_scroll)
                .child(self.thread_body(thread, window, cx))
                .into_any_element(),
            _ => gpui::Empty.into_any_element(),
        };
        v_flex()
            .debug_selector(|| "studio-pane".into())
            .h_full()
            .w_full()
            .bg(cx.theme().colors().editor_background)
            .border_l_1()
            .border_color(cx.theme().colors().border)
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .when(
                matches!(target, PaneTarget::Thread(_)) && thread.is_some(),
                |this| this.child(div().p(px(12.)).child(self.thread_composer.clone())),
            )
            .into_any_element()
    }
}

impl Render for StudioLayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (needs_you, working) = self
            .project
            .map(|project| groups(self.engine.read(cx).board(), project, self.now()))
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        let sidebar = SidebarScene {
            page: self.page,
            open: self.pane.and_then(PaneTarget::thread),
            needs_you,
            working,
            on_action: Rc::new(move |action, window, cx| {
                this.update(cx, |this, cx| match *action {
                    SidebarAction::ShowPage(page) => this.show_page(page, cx),
                    SidebarAction::OpenThread(thread) => {
                        this.open_pane(PaneTarget::Thread(thread), window, cx)
                    }
                })
                .log_err();
            }),
        };
        let sidebar = render_sidebar(sidebar, window, cx);
        let width = window.viewport_size().width;
        let narrow = width < px(NARROW_WINDOW);
        let room = (width - px(SIDEBAR_WIDTH)).max(px(0.));
        let pane_width = if narrow {
            room.min(px(PANE_WIDTH))
        } else {
            (room / 2.).min(px(PANE_WIDTH))
        };
        let pane = self.pane.map(|target| self.render_pane(target, window, cx));
        // The other pages are not built yet.
        let page = (self.page == Page::Chat).then(|| self.chat.clone());
        h_flex()
            .size_full()
            .items_start()
            .bg(cx.theme().colors().editor_background)
            .text_color(cx.theme().colors().text)
            .font_ui(cx)
            .child(sidebar)
            .child(
                h_flex()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(div().flex_1().min_w_0().h_full().children(page))
                    .children(pane.map(|pane| {
                        div()
                            .h_full()
                            .w(pane_width)
                            .flex_none()
                            .when(narrow, |this| {
                                this.absolute().top_0().right_0().occlude().shadow_lg()
                            })
                            .child(pane)
                    })),
            )
    }
}
