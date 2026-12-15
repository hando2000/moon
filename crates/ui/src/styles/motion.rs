use gpui::{App, Subscription, Window, WindowId};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

pub struct MoonDuration;
impl MoonDuration {
    pub const QUICK: Duration = Duration::from_millis(90);
    pub const SWIFT: Duration = Duration::from_millis(160);
    pub const SMOOTH: Duration = Duration::from_millis(240);
    pub const SLOW: Duration = Duration::from_millis(400);
    pub const TIDAL: Duration = Duration::from_millis(800);
    pub const PHASE_STEP: Duration = Duration::from_millis(150);
    pub const ORBIT: Duration = Duration::from_millis(2400);
    pub const REDUCED_CROSSFADE: Duration = Duration::from_millis(120);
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
            _ => 2,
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
    pub fn request_frame_if_due(&self, window: &mut Window) {
        if window.window_handle().window_id() == self.window_id
            && self.budget.borrow_mut().request(
                &mut self.state.borrow_mut(),
                window.is_window_active() && !self.reduce_motion.get(),
                Instant::now(),
            )
        {
            window.request_animation_frame();
        }
    }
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
}
