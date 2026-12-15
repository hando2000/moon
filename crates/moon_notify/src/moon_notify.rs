use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use gpui::{App, Context, EventEmitter, SharedString};
use icons::IconName;
use smallvec::{SmallVec, smallvec};

#[cfg(any(test, feature = "test-support"))]
pub mod contract_tests;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NoticeId(pub u64);

#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum NoticeSource {
    Moon,
    Provider {
        id: SharedString,
        display: SharedString,
        icon: IconName,
    },
    Lsp {
        name: SharedString,
    },
    Update,
    Git,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum NoticeKind {
    Info,
    Success,
    Warning,
    Error,
    AgentDone,
    AgentNeedsYou,
    AgentError,
    Progress { fraction: Option<f32> },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum NoticeActionStyle {
    PrimaryHuman,
    Secondary,
    Ghost,
    DangerGhost,
}

pub struct NoticeAction {
    pub label: SharedString,
    pub action: Box<dyn gpui::Action>,
    pub style: NoticeActionStyle,
    pub keybinding_context: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum NoticeTarget {
    Session {
        session_id: SharedString,
        tool_use_id: Option<SharedString>,
    },
}

pub struct Notice {
    pub source: NoticeSource,
    pub kind: NoticeKind,
    pub title: SharedString,
    pub body: Option<SharedString>,
    pub actions: SmallVec<[NoticeAction; 2]>,
    pub dedupe_key: Option<SharedString>,
    pub target: Option<NoticeTarget>,
    pub created_at: Instant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Channel {
    Toast,
    System,
    CenterOnly,
    Inline,
}

#[derive(Clone, Copy, Debug)]
pub struct RouteContext {
    pub app_focused: bool,
    pub orbit_visible: bool,
    pub session_visible: bool,
    pub run_duration: Option<Duration>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Sound {
    AgentInput,
    AgentDone,
    AgentError,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub channels: SmallVec<[Channel; 2]>,
    pub sound: Option<Sound>,
    pub auto_dismiss: Option<Duration>,
}

pub trait ChannelRouter {
    fn route(&self, notice: &Notice, ctx: &RouteContext) -> Route;
}

pub struct DefaultChannelRouter;

impl ChannelRouter for DefaultChannelRouter {
    fn route(&self, notice: &Notice, ctx: &RouteContext) -> Route {
        let agent = matches!(
            notice.kind,
            NoticeKind::AgentDone | NoticeKind::AgentNeedsYou | NoticeKind::AgentError
        );
        let channels = if agent {
            if !ctx.app_focused {
                smallvec![Channel::System]
            } else if ctx.orbit_visible && ctx.session_visible {
                if notice.kind == NoticeKind::AgentError {
                    smallvec![Channel::Inline, Channel::Toast]
                } else {
                    smallvec![Channel::Inline]
                }
            } else {
                smallvec![Channel::Toast]
            }
        } else if !ctx.app_focused {
            smallvec![Channel::CenterOnly]
        } else {
            smallvec![Channel::Toast]
        };
        let sound = if agent
            && (!ctx.app_focused
                || ctx
                    .run_duration
                    .is_some_and(|duration| duration > Duration::from_secs(20)))
        {
            match notice.kind {
                NoticeKind::AgentNeedsYou => Some(Sound::AgentInput),
                NoticeKind::AgentDone => Some(Sound::AgentDone),
                NoticeKind::AgentError => Some(Sound::AgentError),
                _ => None,
            }
        } else {
            None
        };
        let auto_dismiss = match (&notice.source, notice.kind) {
            (NoticeSource::Update, _) => None,
            (_, NoticeKind::AgentDone | NoticeKind::Info | NoticeKind::Success) => {
                Some(Duration::from_secs(if notice.actions.is_empty() {
                    5
                } else {
                    8
                }))
            }
            _ => None,
        };
        Route {
            channels,
            sound,
            auto_dismiss,
        }
    }
}

pub struct StoredNotice {
    pub id: NoticeId,
    pub notice: Notice,
}

#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum HubEvent {
    Shown { id: NoticeId, at: Instant },
    Hidden(NoticeId),
    MovedToCenter(NoticeId),
}

pub struct NotificationHub {
    visible: VecDeque<NoticeId>,
    history: Vec<StoredNotice>,
    router: Box<dyn ChannelRouter>,
    next_id: u64,
    timers_paused: bool,
}

impl NotificationHub {
    pub fn new(router: Box<dyn ChannelRouter>) -> Self {
        Self {
            visible: VecDeque::new(),
            history: Vec::new(),
            router,
            next_id: 0,
            timers_paused: false,
        }
    }
    pub fn post(&mut self, notice: Notice, ctx: RouteContext, cx: &mut Context<Self>) -> NoticeId {
        if let Some(key) = &notice.dedupe_key
            && let Some(stored) = self.history.iter_mut().find(|stored| {
                stored.notice.dedupe_key.as_ref() == Some(key) && self.visible.contains(&stored.id)
            })
        {
            stored.notice = notice;
            cx.notify();
            return stored.id;
        }
        let route = self.router.route(&notice, &ctx);
        let id = NoticeId(self.next_id);
        self.next_id += 1;
        if route.channels.contains(&Channel::Toast) {
            if self.visible.len() == 3 {
                let removable = self.visible.iter().position(|visible_id| {
                    self.history
                        .iter()
                        .find(|stored| stored.id == *visible_id)
                        .is_some_and(|stored| {
                            !matches!(
                                stored.notice.kind,
                                NoticeKind::AgentNeedsYou
                                    | NoticeKind::AgentError
                                    | NoticeKind::Error
                            )
                        })
                });
                if let Some(index) = removable {
                    if let Some(moved) = self.visible.remove(index) {
                        cx.emit(HubEvent::MovedToCenter(moved));
                    }
                }
            }
            if self.visible.len() < 3 {
                self.visible.push_back(id);
                cx.emit(HubEvent::Shown {
                    id,
                    at: Instant::now(),
                });
            } else {
                cx.emit(HubEvent::MovedToCenter(id));
            }
        }
        self.history.push(StoredNotice { id, notice });
        cx.notify();
        id
    }
    pub fn update(&mut self, id: NoticeId, f: impl FnOnce(&mut Notice), cx: &mut Context<Self>) {
        if let Some(stored) = self.history.iter_mut().find(|stored| stored.id == id) {
            f(&mut stored.notice);
            cx.notify();
        }
    }
    pub fn dismiss(&mut self, id: NoticeId, cx: &mut Context<Self>) {
        if let Some(index) = self.visible.iter().position(|visible| *visible == id) {
            self.visible.remove(index);
            cx.emit(HubEvent::Hidden(id));
            cx.notify();
        }
    }
    pub fn retract(&mut self, id: NoticeId, cx: &mut Context<Self>) {
        self.dismiss(id, cx);
        self.history.retain(|stored| stored.id != id);
        cx.notify();
    }
    pub fn pause_timers(&mut self, paused: bool, cx: &mut Context<Self>) {
        self.timers_paused = paused;
        cx.notify();
    }
    pub fn history(&self) -> &[StoredNotice] {
        &self.history
    }
}
impl EventEmitter<HubEvent> for NotificationHub {}

#[cfg(any(test, feature = "test-support"))]
pub struct RecordingNotificationHub {
    pub notices: Vec<Notice>,
}
#[cfg(any(test, feature = "test-support"))]
impl RecordingNotificationHub {
    pub fn new() -> Self {
        Self {
            notices: Vec::new(),
        }
    }
    pub fn post(&mut self, notice: Notice, _cx: &mut App) {
        self.notices.push(notice);
    }
}
#[cfg(any(test, feature = "test-support"))]
impl Default for RecordingNotificationHub {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use gpui::AppContext;

    #[gpui::test]
    fn duplicate_visible_notices_share_one_toast(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let hub =
                cx.new(|_| super::NotificationHub::new(Box::new(super::DefaultChannelRouter)));
            hub.update(cx, |hub, cx| {
                let notice = || super::Notice {
                    source: super::NoticeSource::Moon,
                    kind: super::NoticeKind::Info,
                    title: "ready".into(),
                    body: None,
                    actions: smallvec::smallvec![],
                    dedupe_key: Some("lsp:ready".into()),
                    target: None,
                    created_at: std::time::Instant::now(),
                };
                let context = super::RouteContext {
                    app_focused: true,
                    orbit_visible: false,
                    session_visible: false,
                    run_duration: None,
                };
                let first = hub.post(notice(), context, cx);
                let second = hub.post(notice(), context, cx);
                assert_eq!(first, second);
                assert_eq!(hub.visible.len(), 1);
                assert_eq!(hub.history().len(), 1);
            });
        });
    }

    #[gpui::test]
    fn full_stack_preserves_notices_that_need_attention(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let hub =
                cx.new(|_| super::NotificationHub::new(Box::new(super::DefaultChannelRouter)));
            hub.update(cx, |hub, cx| {
                let context = super::RouteContext {
                    app_focused: true,
                    orbit_visible: false,
                    session_visible: false,
                    run_duration: None,
                };
                let notice = |kind| super::Notice {
                    source: super::NoticeSource::Moon,
                    kind,
                    title: "test".into(),
                    body: None,
                    actions: smallvec::smallvec![],
                    dedupe_key: None,
                    target: None,
                    created_at: std::time::Instant::now(),
                };
                let first = hub.post(notice(super::NoticeKind::AgentNeedsYou), context, cx);
                let second = hub.post(notice(super::NoticeKind::Info), context, cx);
                let third = hub.post(notice(super::NoticeKind::AgentError), context, cx);
                let fourth = hub.post(notice(super::NoticeKind::Info), context, cx);
                assert_eq!(
                    hub.visible.iter().copied().collect::<Vec<_>>(),
                    vec![first, third, fourth]
                );
                assert!(hub.history().iter().any(|stored| stored.id == second));
                hub.retract(first, cx);
                assert!(!hub.history().iter().any(|stored| stored.id == first));
            });
        });
    }

    #[test]
    fn default_router_contract() {
        crate::contract_tests::routing_table(&crate::DefaultChannelRouter);
    }
}
