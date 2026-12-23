use gpui::{App, EntityId, Hsla, Rgba, Subscription, Window, WindowId};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

pub struct MoonDuration;
impl MoonDuration {
    pub const MENU_OPEN: Duration = Duration::from_millis(120);
    pub const MENU_CLOSE: Duration = Duration::from_millis(80);
    pub const SUBMENU_DELAY: Duration = Duration::from_millis(200);
    pub const QUICK: Duration = Duration::from_millis(90);
    pub const SWIFT: Duration = Duration::from_millis(160);
    pub const SMOOTH: Duration = Duration::from_millis(240);
    pub const SLOW: Duration = Duration::from_millis(400);
    pub const TIDAL: Duration = Duration::from_millis(800);
    pub const PHASE_STEP: Duration = Duration::from_millis(150);
    /// The moon rising 12px on the splash (07 §17.1).
    pub const MOONRISE: Duration = Duration::from_millis(480);
    pub const EMPTY_STATE_BREATH: Duration = Duration::from_secs(4);
    pub const ORBIT: Duration = Duration::from_millis(2400);
    pub const REDUCED_CROSSFADE: Duration = Duration::from_millis(120);
    pub const REDUCED: Duration = Self::REDUCED_CROSSFADE;
}

/// Whether macOS Reduce Motion (or a test override) is on. Callers swap translate/scale
/// motion for a [`MoonDuration::REDUCED`] crossfade when this is true.
pub fn reduced(cx: &App) -> bool {
    cx.reduce_motion()
}

/// Returns `duration`, or the 120ms Reduce Motion crossfade when Reduce Motion is on.
pub fn motion_duration(duration: Duration, cx: &App) -> Duration {
    reduced_duration(duration, reduced(cx))
}

fn reduced_duration(duration: Duration, reduce_motion: bool) -> Duration {
    if reduce_motion {
        MoonDuration::REDUCED
    } else {
        duration
    }
}

pub enum MoonEasing {
    MoonEase,
    Tide,
    Moonset,
    Eclipse,
    Drift,
}
impl MoonEasing {
    pub fn curve(self) -> impl Fn(f32) -> f32 {
        let (x1, y1, x2, y2) = match self {
            Self::MoonEase => (0.22, 1.0, 0.36, 1.0),
            Self::Tide => (0.65, 0.0, 0.35, 1.0),
            Self::Moonset => (0.55, 0.0, 0.75, 0.25),
            Self::Eclipse => (0.7, 0.0, 0.84, 0.0),
            Self::Drift => (0.33, 0.0, 0.67, 1.0),
        };
        gpui::cubic_bezier(x1, y1, x2, y2)
    }
}

/// Hover and press color changes. Motion uses 90ms; Reduce Motion uses the 120ms crossfade.
pub fn hover_press_duration(reduce_motion: bool) -> Duration {
    reduced_duration(MoonDuration::QUICK, reduce_motion)
}

pub fn moon_ease_progress(elapsed: Duration, duration: Duration) -> f32 {
    if duration.is_zero() {
        return 1.0;
    }
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    (MoonEasing::MoonEase.curve())(t)
}

pub fn lerp_hsla(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let from = Rgba::from(from);
    let to = Rgba::from(to);
    Hsla::from(Rgba {
        r: from.r + (to.r - from.r) * t,
        g: from.g + (to.g - from.g) * t,
        b: from.b + (to.b - from.b) * t,
        a: from.a + (to.a - from.a) * t,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoopKind {
    OrbitFocusedSession,
    TaskTrayPhase,
    PhaseLoader,
    AgentAvatar,
    SplashSparkle,
    EmptyStateBreath,
}

impl LoopKind {
    fn priority(self) -> u8 {
        match self {
            Self::OrbitFocusedSession => 0,
            Self::TaskTrayPhase => 1,
            Self::AgentAvatar => 2,
            Self::PhaseLoader | Self::SplashSparkle | Self::EmptyStateBreath => 3,
        }
    }
}

#[derive(Default)]
struct BudgetState {
    leases: Vec<Weak<RefCell<LeaseState>>>,
    frames: u64,
    _window_closed: Option<Subscription>,
}
struct LeaseState {
    kind: LoopKind,
    active: bool,
    last_frame: Option<Instant>,
    /// A frame tick is already waiting for the 30fps slot, so renders don't stack more ticks.
    tick_pending: bool,
    /// Views that asked for the next frame; a lease shared across views redraws all of them.
    views: Vec<EntityId>,
}
pub struct LoopLease {
    state: Rc<RefCell<LeaseState>>,
    budget: Rc<RefCell<BudgetState>>,
    window_id: WindowId,
    reduce_motion: Rc<Cell<bool>>,
    _accessibility_subscription: Subscription,
}
pub struct LoopBudget;
thread_local! { static BUDGETS: RefCell<HashMap<WindowId, Rc<RefCell<BudgetState>>>> = RefCell::new(HashMap::new()); }

impl BudgetState {
    fn acquire(
        budget: &Rc<RefCell<Self>>,
        kind: LoopKind,
        allowed: bool,
    ) -> Option<Rc<RefCell<LeaseState>>> {
        if !allowed {
            return None;
        }
        let mut budget = budget.borrow_mut();
        budget
            .leases
            .retain(|lease| lease.upgrade().is_some_and(|lease| lease.borrow().active));
        if budget.leases.len() >= 2 {
            let lowest = budget
                .leases
                .iter()
                .filter_map(Weak::upgrade)
                .max_by_key(|lease| lease.borrow().kind.priority())?;
            if lowest.borrow().kind.priority() <= kind.priority() {
                return None;
            }
            lowest.borrow_mut().active = false;
            budget
                .leases
                .retain(|lease| lease.upgrade().is_some_and(|lease| lease.borrow().active));
        }
        let lease = Rc::new(RefCell::new(LeaseState {
            kind,
            active: true,
            last_frame: None,
            tick_pending: false,
            views: Vec::new(),
        }));
        budget.leases.push(Rc::downgrade(&lease));
        Some(lease)
    }
    fn request(&mut self, lease: &mut LeaseState, allowed: bool, now: Instant) -> bool {
        if !allowed
            || !lease.active
            || lease
                .last_frame
                .is_some_and(|last| now.duration_since(last) < Duration::from_secs_f64(1.0 / 30.0))
        {
            return false;
        }
        lease.last_frame = Some(now);
        self.frames += 1;
        true
    }
}
impl LoopBudget {
    pub fn acquire(window: &mut Window, cx: &mut App, kind: LoopKind) -> Option<LoopLease> {
        if !window.is_window_active() || cx.reduce_motion() {
            return None;
        }
        let window_id = window.window_handle().window_id();
        let budget = BUDGETS.with_borrow_mut(|budgets| {
            budgets
                .entry(window_id)
                .or_insert_with(|| {
                    let subscription = cx.on_window_closed(move |_, closed_id| {
                        if closed_id == window_id {
                            BUDGETS.with_borrow_mut(|budgets| {
                                budgets.remove(&closed_id);
                            });
                        }
                    });
                    Rc::new(RefCell::new(BudgetState {
                        _window_closed: Some(subscription),
                        ..Default::default()
                    }))
                })
                .clone()
        });
        let state = BudgetState::acquire(&budget, kind, true)?;
        let reduce_motion = Rc::new(Cell::new(cx.reduce_motion()));
        let subscription = cx.observe_accessibility({
            let reduce_motion = reduce_motion.clone();
            move |cx| reduce_motion.set(cx.reduce_motion())
        });
        Some(LoopLease {
            state,
            budget,
            window_id,
            reduce_motion,
            _accessibility_subscription: subscription,
        })
    }
    pub fn active_loops(window: &Window) -> usize {
        BUDGETS.with_borrow(|budgets| {
            budgets
                .get(&window.window_handle().window_id())
                .cloned()
                .map_or(0, |budget| {
                    budget
                        .borrow()
                        .leases
                        .iter()
                        .filter_map(Weak::upgrade)
                        .filter(|lease| lease.borrow().active)
                        .count()
                })
        })
    }
    pub fn frames_requested(window: &Window) -> u64 {
        BUDGETS.with_borrow(|budgets| {
            budgets
                .get(&window.window_handle().window_id())
                .cloned()
                .map_or(0, |budget| budget.borrow().frames)
        })
    }
}
impl LoopLease {
    pub fn is_active(&self) -> bool {
        self.state.borrow().active
    }

    /// Keeps the current view redrawing at up to 30fps. A render that lands before the next
    /// 30fps slot leaves a frame tick waiting for that slot, so the loop never stalls. Every view
    /// that calls this before the tick lands is redrawn by it.
    pub fn request_frame_if_due(&self, window: &mut Window) {
        if window.window_handle().window_id() != self.window_id
            || !window.is_window_active()
            || self.reduce_motion.get()
        {
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            if !state.active {
                return;
            }
            let view = window.current_view();
            if !state.views.contains(&view) {
                state.views.push(view);
            }
            if state.tick_pending {
                return;
            }
            state.tick_pending = true;
        }
        schedule_frame_tick(
            window,
            Rc::downgrade(&self.state),
            Rc::downgrade(&self.budget),
            self.reduce_motion.clone(),
        );
    }
}

fn schedule_frame_tick(
    window: &Window,
    state: Weak<RefCell<LeaseState>>,
    budget: Weak<RefCell<BudgetState>>,
    reduce_motion: Rc<Cell<bool>>,
) {
    window.on_next_frame(move |window, cx| {
        let (Some(state_rc), Some(budget_rc)) = (state.upgrade(), budget.upgrade()) else {
            return;
        };
        let allowed = window.is_window_active() && !reduce_motion.get();
        let mut lease = state_rc.borrow_mut();
        if !allowed || !lease.active {
            lease.tick_pending = false;
            lease.views.clear();
            return;
        }
        if budget_rc
            .borrow_mut()
            .request(&mut lease, true, Instant::now())
        {
            lease.tick_pending = false;
            for view in std::mem::take(&mut lease.views) {
                cx.notify(view);
            }
        } else {
            drop(lease);
            schedule_frame_tick(window, state, budget, reduce_motion);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budget_limits_preempts_and_stops_on_blur() {
        let budget = Rc::new(RefCell::new(BudgetState::default()));
        let low = BudgetState::acquire(&budget, LoopKind::AgentAvatar, true).expect("first lease");
        let phase =
            BudgetState::acquire(&budget, LoopKind::TaskTrayPhase, true).expect("second lease");
        assert!(BudgetState::acquire(&budget, LoopKind::SplashSparkle, true).is_none());
        let orbit = BudgetState::acquire(&budget, LoopKind::OrbitFocusedSession, true)
            .expect("priority lease");
        assert!(!low.borrow().active);
        assert!(BudgetState::acquire(&budget, LoopKind::PhaseLoader, false).is_none());
        let now = Instant::now();
        assert!(
            budget
                .borrow_mut()
                .request(&mut orbit.borrow_mut(), true, now)
        );
        assert!(!budget.borrow_mut().request(
            &mut orbit.borrow_mut(),
            true,
            now + Duration::from_millis(33)
        ));
        assert!(!budget.borrow_mut().request(
            &mut orbit.borrow_mut(),
            false,
            now + Duration::from_secs(1)
        ));
        assert_eq!(budget.borrow().frames, 1);
        drop(phase);
        assert!(BudgetState::acquire(&budget, LoopKind::PhaseLoader, true).is_some());
    }

    #[test]
    fn avatar_preempts_phase_loader_and_splash() {
        let budget = Rc::new(RefCell::new(BudgetState::default()));
        let phase =
            BudgetState::acquire(&budget, LoopKind::PhaseLoader, true).expect("phase lease");
        let splash =
            BudgetState::acquire(&budget, LoopKind::SplashSparkle, true).expect("splash lease");
        let avatar = BudgetState::acquire(&budget, LoopKind::AgentAvatar, true)
            .expect("avatar preempts a loader");
        assert!(avatar.borrow().active);
        assert!(
            !phase.borrow().active || !splash.borrow().active,
            "a loader lease is released so the avatar is not frozen"
        );
        let focused = BudgetState::acquire(&budget, LoopKind::OrbitFocusedSession, true)
            .expect("focused orbit");
        assert!(focused.borrow().active);
    }

    #[test]
    fn hover_press_uses_quick_or_reduced_crossfade() {
        assert_eq!(hover_press_duration(false), MoonDuration::QUICK);
        assert_eq!(hover_press_duration(true), MoonDuration::REDUCED_CROSSFADE);
        assert_eq!(moon_ease_progress(Duration::ZERO, MoonDuration::QUICK), 0.0);
        assert_eq!(
            moon_ease_progress(MoonDuration::QUICK, MoonDuration::QUICK),
            1.0
        );
    }

    #[test]
    fn canonical_durations_and_reduced_swap() {
        assert_eq!(MoonDuration::PHASE_STEP, Duration::from_millis(150));
        assert_eq!(MoonDuration::QUICK, Duration::from_millis(90));
        assert_eq!(MoonDuration::SWIFT, Duration::from_millis(160));
        assert_eq!(MoonDuration::SMOOTH, Duration::from_millis(240));
        assert_eq!(MoonDuration::SLOW, Duration::from_millis(400));
        assert_eq!(MoonDuration::MOONRISE, Duration::from_millis(480));
        assert_eq!(MoonDuration::TIDAL, Duration::from_millis(800));
        assert_eq!(MoonDuration::REDUCED, Duration::from_millis(120));
        assert_eq!(
            reduced_duration(MoonDuration::MOONRISE, false),
            MoonDuration::MOONRISE
        );
        assert_eq!(
            reduced_duration(MoonDuration::MOONRISE, true),
            MoonDuration::REDUCED
        );
    }

    #[gpui::test]
    fn reduced_reads_the_accessibility_setting(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion_override(Some(true));
            assert!(reduced(cx));
            assert_eq!(
                motion_duration(MoonDuration::SMOOTH, cx),
                MoonDuration::REDUCED
            );
            cx.set_reduce_motion_override(Some(false));
            assert!(!reduced(cx));
            assert_eq!(
                motion_duration(MoonDuration::SMOOTH, cx),
                MoonDuration::SMOOTH
            );
        });
    }

    #[test]
    fn empty_state_breath_respects_max_two_and_priority() {
        let budget = Rc::new(RefCell::new(BudgetState::default()));
        let first =
            BudgetState::acquire(&budget, LoopKind::EmptyStateBreath, true).expect("first breath");
        let second =
            BudgetState::acquire(&budget, LoopKind::EmptyStateBreath, true).expect("second breath");
        assert!(
            BudgetState::acquire(&budget, LoopKind::EmptyStateBreath, true).is_none(),
            "LoopBudget max-2 refuses a third EmptyStateBreath lease"
        );
        assert!(first.borrow().active);
        assert!(second.borrow().active);
        let avatar = BudgetState::acquire(&budget, LoopKind::AgentAvatar, true)
            .expect("avatar preempts empty breath");
        assert!(avatar.borrow().active);
        assert!(
            !first.borrow().active || !second.borrow().active,
            "an EmptyStateBreath lease yields to higher-priority AgentAvatar"
        );
        assert!(BudgetState::acquire(&budget, LoopKind::EmptyStateBreath, false).is_none());
    }
}
