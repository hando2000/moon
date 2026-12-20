use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Task};
use icons::IconName;
use settings::{Settings, SettingsStore};
use settings_content::NotificationSettingsContent;
use smallvec::{SmallVec, smallvec};

mod router;
pub use router::{ApprovalReminders, DefaultChannelRouter};

#[cfg(any(test, feature = "test-support"))]
pub mod contract_tests;

/// Maximum number of simultaneously visible toasts (BR-25, 07 §7).
pub const MAX_TOAST_LIMIT: u8 = 3;

/// Age threshold separating the `Now` and `Earlier` groups in Notification center (04 C.12.2).
pub const NOTIFICATION_NOW_WINDOW: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotificationSettings {
    /// Maximum visible toasts (always clamped to `1..=3` per BR-25).
    pub toast_limit: u8,
    /// Whether system notifications are sent when Moon is unfocused.
    pub system_when_inactive: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            toast_limit: MAX_TOAST_LIMIT,
            system_when_inactive: true,
        }
    }
}

impl Settings for NotificationSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let notifications = content.namespace::<NotificationSettingsContent>();
        Self {
            toast_limit: clamp_toast_limit(
                notifications
                    .and_then(|value| value.toast_limit)
                    .unwrap_or(MAX_TOAST_LIMIT),
            ),
            system_when_inactive: notifications
                .and_then(|value| value.system_when_inactive)
                .unwrap_or(true),
        }
    }
}

pub fn clamp_toast_limit(limit: u8) -> u8 {
    limit.clamp(1, MAX_TOAST_LIMIT)
}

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

impl NoticeKind {
    /// Returns true for notices that require human attention and must not be evicted by BR-25
    /// or auto-dismissed by BR-26.
    pub fn requires_attention(self) -> bool {
        matches!(
            self,
            NoticeKind::AgentNeedsYou | NoticeKind::AgentError | NoticeKind::Error
        )
    }

    /// Returns true for notices that belong to the `Agents` category in Notification center.
    pub fn is_agent_kind(self) -> bool {
        matches!(
            self,
            NoticeKind::AgentDone | NoticeKind::AgentNeedsYou | NoticeKind::AgentError
        )
    }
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

impl Notice {
    /// Returns true when this notice belongs to the `Agents` tab in Notification center.
    pub fn is_agent_notice(&self) -> bool {
        matches!(self.source, NoticeSource::Provider { .. }) || self.kind.is_agent_kind()
    }
}

/// Filter tabs supported by the Notification center (04 C.12.2).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NoticeFilter {
    #[default]
    All,
    Agents,
    System,
}

impl NoticeFilter {
    pub fn matches(self, notice: &Notice) -> bool {
        match self {
            Self::All => true,
            Self::Agents => notice.is_agent_notice(),
            Self::System => !notice.is_agent_notice(),
        }
    }
}

/// Chronological bucket in Notification center (`Now` vs `Earlier`, 04 C.12.2).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoticeGroup {
    Now,
    Earlier,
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

impl Default for RouteContext {
    fn default() -> Self {
        Self {
            app_focused: true,
            orbit_visible: false,
            session_visible: false,
            run_duration: None,
        }
    }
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

struct ToastTimer {
    total: Duration,
    remaining: Duration,
    started_at: Option<Instant>,
    _task: Option<Task<()>>,
}

struct NoticeMeta {
    route_context: RouteContext,
    posted_at: Instant,
    read: bool,
    timer: Option<ToastTimer>,
}

pub struct NotificationHub {
    visible: VecDeque<NoticeId>,
    history: Vec<StoredNotice>,
    meta: HashMap<NoticeId, NoticeMeta>,
    router: Box<dyn ChannelRouter>,
    next_id: u64,
    timers_paused: bool,
    toast_limit_override: Option<u8>,
    overflow_count: usize,
}

impl NotificationHub {
    pub fn new(router: Box<dyn ChannelRouter>) -> Self {
        Self {
            visible: VecDeque::new(),
            history: Vec::new(),
            meta: HashMap::new(),
            router,
            next_id: 0,
            timers_paused: false,
            toast_limit_override: None,
            overflow_count: 0,
        }
    }

    pub fn toast_limit(&self, cx: &App) -> usize {
        if let Some(limit) = self.toast_limit_override {
            return usize::from(clamp_toast_limit(limit));
        }
        let configured = NotificationSettings::try_get(cx)
            .map(|settings| settings.toast_limit)
            .unwrap_or(MAX_TOAST_LIMIT);
        usize::from(clamp_toast_limit(configured))
    }

    pub fn set_toast_limit(&mut self, limit: u8, cx: &mut Context<Self>) {
        let clamped = clamp_toast_limit(limit);
        self.toast_limit_override = Some(clamped);
        let max_visible = usize::from(clamped);
        while self.visible.len() > max_visible {
            if !self.evict_oldest_removable(cx) {
                break;
            }
        }
        cx.notify();
    }

    pub fn visible_ids(&self) -> Vec<NoticeId> {
        self.visible.iter().copied().collect()
    }

    pub fn visible_notices(&self) -> Vec<&StoredNotice> {
        self.visible
            .iter()
            .filter_map(|id| self.notice(*id))
            .collect()
    }

    pub fn notice(&self, id: NoticeId) -> Option<&StoredNotice> {
        self.history.iter().find(|stored| stored.id == id)
    }

    pub fn is_visible(&self, id: NoticeId) -> bool {
        self.visible.contains(&id)
    }

    pub fn timers_paused(&self) -> bool {
        self.timers_paused
    }

    pub fn overflow_count(&self) -> usize {
        self.overflow_count
    }

    pub fn clear_overflow_count(&mut self, cx: &mut Context<Self>) {
        if self.overflow_count > 0 {
            self.overflow_count = 0;
            cx.notify();
        }
    }

    pub fn unread_count(&self) -> usize {
        self.history
            .iter()
            .filter(|stored| self.meta.get(&stored.id).is_some_and(|meta| !meta.read))
            .count()
    }

    pub fn has_unread_attention(&self) -> bool {
        self.history.iter().any(|stored| {
            stored.notice.kind == NoticeKind::AgentNeedsYou
                && (self.is_visible(stored.id)
                    || self.meta.get(&stored.id).is_some_and(|meta| !meta.read))
        })
    }

    pub fn is_read(&self, id: NoticeId) -> bool {
        self.meta.get(&id).is_none_or(|meta| meta.read)
    }

    pub fn posted_at(&self, id: NoticeId) -> Option<Instant> {
        self.meta.get(&id).map(|meta| meta.posted_at)
    }

    pub fn group_for(&self, id: NoticeId, now: Instant) -> NoticeGroup {
        if self.is_visible(id) {
            return NoticeGroup::Now;
        }
        let Some(meta) = self.meta.get(&id) else {
            return NoticeGroup::Earlier;
        };
        if !meta.read || now.saturating_duration_since(meta.posted_at) <= NOTIFICATION_NOW_WINDOW {
            NoticeGroup::Now
        } else {
            NoticeGroup::Earlier
        }
    }

    /// Returns the remaining fraction (`0.0..=1.0`) of a visible toast's auto-dismiss timer,
    /// or `None` for sticky toasts.
    pub fn timer_progress(&self, id: NoticeId, now: Instant) -> Option<f32> {
        let timer = self.meta.get(&id)?.timer.as_ref()?;
        if timer.total.is_zero() {
            return Some(0.0);
        }
        let remaining = match timer.started_at {
            Some(started_at) => timer
                .remaining
                .saturating_sub(now.saturating_duration_since(started_at)),
            None => timer.remaining,
        };
        Some((remaining.as_secs_f32() / timer.total.as_secs_f32()).clamp(0.0, 1.0))
    }

    pub fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        let mut changed = self.overflow_count > 0;
        self.overflow_count = 0;
        for meta in self.meta.values_mut() {
            if !meta.read {
                meta.read = true;
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

    pub fn mark_read(&mut self, id: NoticeId, cx: &mut Context<Self>) {
        if let Some(meta) = self.meta.get_mut(&id)
            && !meta.read
        {
            meta.read = true;
            cx.notify();
        }
    }

    pub fn clear_history(&mut self, cx: &mut Context<Self>) {
        let visible_ids: Vec<NoticeId> = self.visible.drain(..).collect();
        for id in visible_ids {
            cx.emit(HubEvent::Hidden(id));
        }
        self.history.clear();
        self.meta.clear();
        self.overflow_count = 0;
        cx.notify();
    }

    fn route_notice(&self, notice: &Notice, ctx: &RouteContext, cx: &App) -> Route {
        let mut route = self.router.route(notice, ctx);
        let system_allowed = cx
            .try_global::<SettingsStore>()
            .and_then(|store| {
                store
                    .merged_settings()
                    .namespace::<NotificationSettingsContent>()
                    .and_then(|settings| settings.system_when_inactive)
            })
            .unwrap_or(true);
        if !system_allowed {
            route.channels.retain(|channel| *channel != Channel::System);
        }
        route
    }

    pub fn post(&mut self, notice: Notice, ctx: RouteContext, cx: &mut Context<Self>) -> NoticeId {
        let route = self.route_notice(&notice, &ctx, cx);
        if route.channels.is_empty() {
            let id = NoticeId(self.next_id);
            self.next_id += 1;
            return id;
        }
        let now = cx.background_executor().now();
        if let Some(key) = &notice.dedupe_key
            && let Some(existing_id) = self
                .history
                .iter()
                .find(|stored| {
                    stored.notice.dedupe_key.as_ref() == Some(key)
                        && self.visible.contains(&stored.id)
                })
                .map(|stored| stored.id)
        {
            if let Some(stored) = self
                .history
                .iter_mut()
                .find(|stored| stored.id == existing_id)
            {
                stored.notice = notice;
            }
            if let Some(meta) = self.meta.get_mut(&existing_id) {
                meta.route_context = ctx;
                meta.posted_at = now;
                meta.read = false;
                meta.timer = None;
            }
            self.arm_timer(existing_id, route.auto_dismiss, cx);
            cx.notify();
            return existing_id;
        }

        let id = NoticeId(self.next_id);
        self.next_id += 1;

        self.history.push(StoredNotice { id, notice });
        self.meta.insert(
            id,
            NoticeMeta {
                route_context: ctx,
                posted_at: now,
                read: false,
                timer: None,
            },
        );

        let limit = self.toast_limit(cx);
        if route.channels.contains(&Channel::Toast) {
            if self.visible.len() >= limit {
                self.evict_oldest_removable(cx);
            }
            if self.visible.len() < limit {
                self.visible.push_back(id);
                cx.emit(HubEvent::Shown {
                    id,
                    at: Instant::now(),
                });
                self.arm_timer(id, route.auto_dismiss, cx);
            } else {
                self.overflow_count += 1;
                cx.emit(HubEvent::MovedToCenter(id));
            }
        }
        cx.notify();
        id
    }

    pub fn update(&mut self, id: NoticeId, f: impl FnOnce(&mut Notice), cx: &mut Context<Self>) {
        let Some(stored) = self.history.iter_mut().find(|stored| stored.id == id) else {
            return;
        };
        f(&mut stored.notice);

        if self.visible.contains(&id) {
            let ctx = self
                .meta
                .get(&id)
                .map(|meta| meta.route_context)
                .unwrap_or_default();
            let auto_dismiss = self.router.route(&stored.notice, &ctx).auto_dismiss;
            let had_timer = self.meta.get(&id).is_some_and(|meta| meta.timer.is_some());
            match (had_timer, auto_dismiss) {
                (false, Some(duration)) => self.arm_timer(id, Some(duration), cx),
                (true, None) => {
                    if let Some(meta) = self.meta.get_mut(&id) {
                        meta.timer = None;
                    }
                }
                _ => {}
            }
        }
        cx.notify();
    }

    pub fn dismiss(&mut self, id: NoticeId, cx: &mut Context<Self>) {
        if let Some(index) = self.visible.iter().position(|visible| *visible == id) {
            self.visible.remove(index);
            if let Some(meta) = self.meta.get_mut(&id) {
                meta.timer = None;
            }
            cx.emit(HubEvent::Hidden(id));
            cx.notify();
        }
    }

    pub fn retract(&mut self, id: NoticeId, cx: &mut Context<Self>) {
        self.dismiss(id, cx);
        self.history.retain(|stored| stored.id != id);
        self.meta.remove(&id);
        cx.notify();
    }

    pub fn pause_timers(&mut self, paused: bool, cx: &mut Context<Self>) {
        if self.timers_paused == paused {
            return;
        }
        self.timers_paused = paused;
        let now = cx.background_executor().now();
        let visible_ids: Vec<NoticeId> = self.visible.iter().copied().collect();

        if paused {
            for id in visible_ids {
                if let Some(timer) = self.meta.get_mut(&id).and_then(|meta| meta.timer.as_mut()) {
                    if let Some(started_at) = timer.started_at.take() {
                        timer.remaining = timer
                            .remaining
                            .saturating_sub(now.saturating_duration_since(started_at));
                    }
                    timer._task = None;
                }
            }
        } else {
            let mut expired = Vec::new();
            let mut to_resume = Vec::new();
            for id in visible_ids {
                if let Some(timer) = self.meta.get(&id).and_then(|meta| meta.timer.as_ref()) {
                    if timer.remaining.is_zero() {
                        expired.push(id);
                    } else {
                        to_resume.push((id, timer.remaining));
                    }
                }
            }
            for id in expired {
                self.dismiss(id, cx);
            }
            for (id, remaining) in to_resume {
                let task = self.spawn_dismiss_task(id, remaining, cx);
                if let Some(timer) = self.meta.get_mut(&id).and_then(|meta| meta.timer.as_mut()) {
                    timer.started_at = Some(now);
                    timer._task = Some(task);
                }
            }
        }
        cx.notify();
    }

    pub fn history(&self) -> &[StoredNotice] {
        &self.history
    }

    fn evict_oldest_removable(&mut self, cx: &mut Context<Self>) -> bool {
        let removable = self.visible.iter().position(|visible_id| {
            self.history
                .iter()
                .find(|stored| stored.id == *visible_id)
                .is_some_and(|stored| !stored.notice.kind.requires_attention())
        });
        let Some(index) = removable else {
            return false;
        };
        if let Some(moved) = self.visible.remove(index) {
            if let Some(meta) = self.meta.get_mut(&moved) {
                meta.timer = None;
            }
            self.overflow_count += 1;
            cx.emit(HubEvent::MovedToCenter(moved));
            return true;
        }
        false
    }

    fn arm_timer(&mut self, id: NoticeId, duration: Option<Duration>, cx: &mut Context<Self>) {
        let Some(duration) = duration else {
            if let Some(meta) = self.meta.get_mut(&id) {
                meta.timer = None;
            }
            return;
        };
        let now = cx.background_executor().now();
        let (started_at, task) = if self.timers_paused {
            (None, None)
        } else {
            (Some(now), Some(self.spawn_dismiss_task(id, duration, cx)))
        };
        if let Some(meta) = self.meta.get_mut(&id) {
            meta.timer = Some(ToastTimer {
                total: duration,
                remaining: duration,
                started_at,
                _task: task,
            });
        }
    }

    fn spawn_dismiss_task(
        &self,
        id: NoticeId,
        duration: Duration,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |hub, cx| {
                if !hub.timers_paused && hub.visible.contains(&id) {
                    hub.dismiss(id, cx);
                }
            });
        })
    }
}

impl EventEmitter<HubEvent> for NotificationHub {}

struct GlobalNotificationHub(Entity<NotificationHub>);

impl Global for GlobalNotificationHub {}

/// Registers `NotificationSettings` (when `SettingsStore` is present) and ensures the
/// application-wide [`NotificationHub`] exists.
pub fn init(cx: &mut App) {
    if cx.has_global::<SettingsStore>() {
        NotificationSettings::register(cx);
    }
    let _ = ensure_global_hub(cx);
}

/// Returns the global [`NotificationHub`], creating it with [`DefaultChannelRouter`] if needed.
pub fn ensure_global_hub(cx: &mut App) -> Entity<NotificationHub> {
    if let Some(global) = cx.try_global::<GlobalNotificationHub>() {
        return global.0.clone();
    }
    let hub = cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter)));
    cx.set_global(GlobalNotificationHub(hub.clone()));
    hub
}

/// Returns the global [`NotificationHub`] if initialized.
pub fn try_global_hub(cx: &App) -> Option<Entity<NotificationHub>> {
    cx.try_global::<GlobalNotificationHub>()
        .map(|global| global.0.clone())
}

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
    use std::{
        cell::RefCell,
        rc::Rc,
        time::{Duration, Instant},
    };

    use gpui::{AppContext, UpdateGlobal as _};
    use icons::IconName;
    use smallvec::smallvec;

    use super::*;

    gpui::actions!(moon_notify_test, [TestAction]);

    fn make_notice(kind: NoticeKind) -> Notice {
        Notice {
            source: NoticeSource::Moon,
            kind,
            title: "test".into(),
            body: None,
            actions: smallvec![],
            dedupe_key: None,
            target: None,
            created_at: Instant::now(),
        }
    }

    #[gpui::test]
    fn inactive_update_is_not_added_to_history(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let hub = cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter)));
            hub.update(cx, |hub, cx| {
                let notice = Notice {
                    source: NoticeSource::Update,
                    ..make_notice(NoticeKind::Info)
                };
                let context = RouteContext {
                    app_focused: false,
                    ..RouteContext::default()
                };
                hub.post(notice, context, cx);
                assert!(hub.history().is_empty());
            });
        });
    }

    #[gpui::test]
    fn inactive_agent_is_omitted_when_system_notifications_are_off(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .namespace_mut::<settings::NotificationSettingsContent>()
                        .system_when_inactive = Some(false);
                });
            });
            let hub = cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter)));
            hub.update(cx, |hub, cx| {
                let context = RouteContext {
                    app_focused: false,
                    ..RouteContext::default()
                };
                hub.post(make_notice(NoticeKind::AgentDone), context, cx);
                assert!(hub.history().is_empty());
            });
        });
    }

    #[gpui::test]
    fn duplicate_visible_notices_share_one_toast(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let hub = cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter)));
            hub.update(cx, |hub, cx| {
                let notice = || Notice {
                    dedupe_key: Some("lsp:ready".into()),
                    title: "ready".into(),
                    ..make_notice(NoticeKind::Info)
                };
                let context = RouteContext::default();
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
            let hub = cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter)));
            hub.update(cx, |hub, cx| {
                let context = RouteContext::default();
                let first = hub.post(make_notice(NoticeKind::AgentNeedsYou), context, cx);
                let second = hub.post(make_notice(NoticeKind::Info), context, cx);
                let third = hub.post(make_notice(NoticeKind::AgentError), context, cx);
                let fourth = hub.post(make_notice(NoticeKind::Info), context, cx);
                assert_eq!(hub.visible_ids(), vec![first, third, fourth]);
                assert!(hub.history().iter().any(|stored| stored.id == second));
                assert_eq!(hub.overflow_count(), 1);
                hub.retract(first, cx);
                assert!(!hub.history().iter().any(|stored| stored.id == first));
            });
        });
    }

    #[gpui::test]
    fn ac_08_2_fourth_toast_moves_oldest_non_attention_toast_to_center(
        cx: &mut gpui::TestAppContext,
    ) {
        let events = Rc::new(RefCell::new(Vec::<HubEvent>::new()));
        let hub = cx.update(|cx| {
            let hub = cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter)));
            let events = events.clone();
            cx.subscribe(&hub, move |_, event, _| {
                events.borrow_mut().push(*event);
            })
            .detach();
            hub
        });

        let (first, second, third, fourth) = hub.update(cx, |hub, cx| {
            let ctx = RouteContext::default();
            let first = hub.post(make_notice(NoticeKind::Info), ctx, cx);
            let second = hub.post(make_notice(NoticeKind::AgentNeedsYou), ctx, cx);
            let third = hub.post(make_notice(NoticeKind::Success), ctx, cx);
            let fourth = hub.post(make_notice(NoticeKind::Info), ctx, cx);
            (first, second, third, fourth)
        });

        hub.read_with(cx, |hub, _| {
            assert_eq!(hub.visible_ids(), vec![second, third, fourth]);
            assert_eq!(hub.overflow_count(), 1);
            assert!(hub.notice(first).is_some());
        });
        assert!(
            events
                .borrow()
                .iter()
                .any(|event| matches!(event, HubEvent::MovedToCenter(id) if *id == first))
        );
    }

    #[gpui::test]
    fn br_25_all_attention_stack_routes_fourth_to_center_and_counts_overflow(
        cx: &mut gpui::TestAppContext,
    ) {
        let events = Rc::new(RefCell::new(Vec::<HubEvent>::new()));
        let hub = cx.update(|cx| {
            let hub = cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter)));
            let events = events.clone();
            cx.subscribe(&hub, move |_, event, _| {
                events.borrow_mut().push(*event);
            })
            .detach();
            hub
        });

        let (first, second, third, fourth) = hub.update(cx, |hub, cx| {
            let ctx = RouteContext::default();
            let first = hub.post(make_notice(NoticeKind::AgentNeedsYou), ctx, cx);
            let second = hub.post(make_notice(NoticeKind::AgentError), ctx, cx);
            let third = hub.post(make_notice(NoticeKind::Error), ctx, cx);
            let fourth = hub.post(make_notice(NoticeKind::Info), ctx, cx);
            (first, second, third, fourth)
        });

        hub.read_with(cx, |hub, _| {
            assert_eq!(hub.visible_ids(), vec![first, second, third]);
            assert!(!hub.is_visible(fourth));
            assert!(hub.notice(fourth).is_some());
            assert_eq!(hub.overflow_count(), 1);
        });
        assert!(
            events
                .borrow()
                .iter()
                .any(|event| matches!(event, HubEvent::MovedToCenter(id) if *id == fourth))
        );
    }

    #[gpui::test]
    fn br_25_toast_limit_setting_is_clamped_to_max_three(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let mut store = SettingsStore::test(cx);
            store
                .set_user_settings(r#"{"notifications": {"toast_limit": 9}}"#, cx)
                .unwrap();
            cx.set_global(store);
            init(cx);
            assert_eq!(NotificationSettings::get_global(cx).toast_limit, 3);

            let hub = ensure_global_hub(cx);
            hub.update(cx, |hub, cx| {
                assert_eq!(hub.toast_limit(cx), 3);
                hub.set_toast_limit(0, cx);
                assert_eq!(hub.toast_limit(cx), 1);
                hub.set_toast_limit(10, cx);
                assert_eq!(hub.toast_limit(cx), 3);
            });
        });
    }

    #[gpui::test]
    async fn br_26_auto_dismiss_5s_8s_and_sticky_notices(cx: &mut gpui::TestAppContext) {
        let hub = cx.update(|cx| cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter))));

        let (info_id, action_id, sticky_id) = hub.update(cx, |hub, cx| {
            let ctx = RouteContext::default();
            let info_id = hub.post(make_notice(NoticeKind::Info), ctx, cx);
            let mut with_action = make_notice(NoticeKind::Success);
            with_action.actions.push(NoticeAction {
                label: "Undo".into(),
                action: Box::new(TestAction),
                style: NoticeActionStyle::Secondary,
                keybinding_context: None,
            });
            let action_id = hub.post(with_action, ctx, cx);
            let sticky_id = hub.post(make_notice(NoticeKind::AgentNeedsYou), ctx, cx);
            (info_id, action_id, sticky_id)
        });

        cx.executor().advance_clock(Duration::from_secs(4));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| {
            assert!(hub.is_visible(info_id));
            assert!(hub.is_visible(action_id));
            assert!(hub.is_visible(sticky_id));
        });

        // At 5s: plain Info auto-dismisses; 8s action toast and sticky AgentNeedsYou remain.
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| {
            assert!(!hub.is_visible(info_id));
            assert!(hub.notice(info_id).is_some());
            assert!(hub.is_visible(action_id));
            assert!(hub.is_visible(sticky_id));
        });

        // At 8s: action toast auto-dismisses; sticky AgentNeedsYou remains indefinitely.
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| {
            assert!(!hub.is_visible(action_id));
            assert!(hub.is_visible(sticky_id));
        });

        cx.executor().advance_clock(Duration::from_secs(60));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| {
            assert!(hub.is_visible(sticky_id));
        });
    }

    #[gpui::test]
    async fn br_26_pause_timers_halts_and_resumes_auto_dismiss(cx: &mut gpui::TestAppContext) {
        let hub = cx.update(|cx| cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter))));

        let id = hub.update(cx, |hub, cx| {
            hub.post(make_notice(NoticeKind::Info), RouteContext::default(), cx)
        });

        // Advance 3s out of 5s.
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, cx| {
            assert!(hub.is_visible(id));
            let progress = hub
                .timer_progress(id, cx.background_executor().now())
                .expect("auto-dismiss progress");
            assert!((progress - 0.4).abs() < 0.05);
        });

        // Pause on hover/focus/inactive: even after 30s, toast must remain visible.
        hub.update(cx, |hub, cx| hub.pause_timers(true, cx));
        cx.executor().advance_clock(Duration::from_secs(30));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| {
            assert!(hub.is_visible(id));
        });

        // Resume: 2s remaining -> still visible after 1s, dismissed after 2s.
        hub.update(cx, |hub, cx| hub.pause_timers(false, cx));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| {
            assert!(hub.is_visible(id));
        });

        cx.executor().advance_clock(Duration::from_secs(1));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| {
            assert!(!hub.is_visible(id));
        });
    }

    #[gpui::test]
    async fn progress_update_to_success_starts_auto_dismiss(cx: &mut gpui::TestAppContext) {
        let hub = cx.update(|cx| cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter))));

        let id = hub.update(cx, |hub, cx| {
            hub.post(
                make_notice(NoticeKind::Progress {
                    fraction: Some(0.5),
                }),
                RouteContext::default(),
                cx,
            )
        });

        cx.executor().advance_clock(Duration::from_secs(20));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| assert!(hub.is_visible(id)));

        hub.update(cx, |hub, cx| {
            hub.update(id, |notice| notice.kind = NoticeKind::Success, cx);
        });

        cx.executor().advance_clock(Duration::from_secs(5));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| assert!(!hub.is_visible(id)));
    }

    #[gpui::test]
    async fn dedupe_updates_visible_toast_and_resets_timer(cx: &mut gpui::TestAppContext) {
        let hub = cx.update(|cx| cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter))));
        let mut first_notice = make_notice(NoticeKind::Info);
        first_notice.dedupe_key = Some("lsp:rust-analyzer:ready".into());
        first_notice.title = "Rust starting".into();

        let id = hub.update(cx, |hub, cx| {
            hub.post(first_notice, RouteContext::default(), cx)
        });

        cx.executor().advance_clock(Duration::from_secs(4));
        cx.executor().run_until_parked();

        let mut second_notice = make_notice(NoticeKind::Success);
        second_notice.dedupe_key = Some("lsp:rust-analyzer:ready".into());
        second_notice.title = "Rust is ready".into();
        let second_id = hub.update(cx, |hub, cx| {
            hub.post(second_notice, RouteContext::default(), cx)
        });
        assert_eq!(id, second_id);

        // 3s after second post (7s since first): still visible because timer reset to 5s.
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| {
            assert!(hub.is_visible(id));
            assert_eq!(
                hub.notice(id).unwrap().notice.title.as_ref(),
                "Rust is ready"
            );
        });

        cx.executor().advance_clock(Duration::from_secs(2));
        cx.executor().run_until_parked();
        hub.read_with(cx, |hub, _| assert!(!hub.is_visible(id)));
    }

    #[gpui::test]
    async fn notification_center_filters_groups_and_read_state(cx: &mut gpui::TestAppContext) {
        let hub = cx.update(|cx| cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter))));
        let ctx = RouteContext::default();

        let (agent_id, system_id) = hub.update(cx, |hub, cx| {
            let mut agent = make_notice(NoticeKind::AgentDone);
            agent.source = NoticeSource::Provider {
                id: "claude".into(),
                display: "Claude Code".into(),
                icon: IconName::Sparkle,
            };
            let agent_id = hub.post(agent, ctx, cx);

            let mut system = make_notice(NoticeKind::Info);
            system.source = NoticeSource::Lsp {
                name: "rust-analyzer".into(),
            };
            let system_id = hub.post(system, ctx, cx);
            (agent_id, system_id)
        });

        hub.read_with(cx, |hub, cx| {
            assert_eq!(hub.unread_count(), 2);
            let agent_notice = &hub.notice(agent_id).unwrap().notice;
            let system_notice = &hub.notice(system_id).unwrap().notice;
            assert!(NoticeFilter::All.matches(agent_notice));
            assert!(NoticeFilter::Agents.matches(agent_notice));
            assert!(!NoticeFilter::System.matches(agent_notice));
            assert!(NoticeFilter::System.matches(system_notice));
            assert!(!NoticeFilter::Agents.matches(system_notice));
            assert_eq!(
                hub.group_for(agent_id, cx.background_executor().now()),
                NoticeGroup::Now
            );
        });

        hub.update(cx, |hub, cx| {
            hub.mark_read(agent_id, cx);
            hub.mark_read(agent_id, cx);
            assert!(hub.is_read(agent_id));
            assert!(!hub.is_read(system_id));
            assert_eq!(hub.unread_count(), 1);
        });

        // Mark read and advance beyond Now window -> Earlier once dismissed.
        hub.update(cx, |hub, cx| {
            hub.mark_all_read(cx);
            hub.dismiss(agent_id, cx);
        });
        cx.executor()
            .advance_clock(NOTIFICATION_NOW_WINDOW + Duration::from_secs(10));
        cx.executor().run_until_parked();

        hub.read_with(cx, |hub, cx| {
            assert_eq!(hub.unread_count(), 0);
            assert_eq!(
                hub.group_for(agent_id, cx.background_executor().now()),
                NoticeGroup::Earlier
            );
        });

        hub.update(cx, |hub, cx| hub.clear_history(cx));
        hub.read_with(cx, |hub, _| {
            assert!(hub.history().is_empty());
            assert!(hub.visible_ids().is_empty());
        });
    }

    #[test]
    fn default_router_contract() {
        crate::contract_tests::routing_table(&DefaultChannelRouter);
    }
}
