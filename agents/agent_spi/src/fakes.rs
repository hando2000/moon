//! Fakes for the v1 interfaces (03 §1.5), so consumers can start before the real
//! implementations land.

use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::Rc,
};

use async_trait::async_trait;
use collections::HashMap;
use gpui::{App, Window};
use parking_lot::Mutex;

use crate::{
    AgentMode, AgentProfileId, AgentSessionDirectory, CancellationToken, PermissionDecision,
    PermissionGate, PermissionRequest, ProviderAvailability, ProviderStatusSource,
    SessionHandle, SessionPhase, SessionSummary, SessionTarget, StartRefused, TurnRequest,
};

/// Answers from a script, in order. With nothing scripted it waits for `cancel`, as a person
/// who never answers would (P1).
#[derive(Default)]
pub struct FakePermissionGate {
    script: Mutex<VecDeque<PermissionDecision>>,
    requests: Mutex<Vec<(PermissionRequest, AgentMode)>>,
}

impl FakePermissionGate {
    pub fn new(script: impl IntoIterator<Item = PermissionDecision>) -> Self {
        Self {
            script: Mutex::new(script.into_iter().collect()),
            requests: Mutex::default(),
        }
    }

    pub fn push(&self, decision: PermissionDecision) {
        self.script.lock().push_back(decision);
    }

    pub fn requests(&self) -> Vec<(PermissionRequest, AgentMode)> {
        self.requests.lock().clone()
    }
}

#[async_trait]
impl PermissionGate for FakePermissionGate {
    async fn decide(
        &self,
        request: PermissionRequest,
        mode: AgentMode,
        cancel: CancellationToken,
    ) -> PermissionDecision {
        self.requests.lock().push((request, mode));
        if cancel.is_cancelled() {
            return PermissionDecision::Cancelled;
        }
        let scripted = self.script.lock().pop_front();
        match scripted {
            Some(decision) => decision,
            None => {
                cancel.cancelled().await;
                PermissionDecision::Cancelled
            }
        }
    }
}

#[derive(Default)]
pub struct FakeProviderStatus {
    statuses: Mutex<HashMap<AgentProfileId, ProviderAvailability>>,
    /// What each skipped provider showed before it was skipped; `None` when it had no status.
    skipped: Mutex<HashMap<AgentProfileId, Option<ProviderAvailability>>>,
    refreshes: Mutex<Vec<Option<AgentProfileId>>>,
}

impl FakeProviderStatus {
    pub fn set(&self, id: AgentProfileId, availability: ProviderAvailability) {
        // Same lock order as `skip`, so a concurrent skip cannot slip in between.
        let mut statuses = self.statuses.lock();
        let mut skipped = self.skipped.lock();
        if let Some(before_skip) = skipped.get_mut(&id) {
            *before_skip = Some(availability);
            return;
        }
        statuses.insert(id, availability);
    }

    pub fn refreshes(&self) -> Vec<Option<AgentProfileId>> {
        self.refreshes.lock().clone()
    }
}

impl ProviderStatusSource for FakeProviderStatus {
    fn status(&self, id: &AgentProfileId) -> ProviderAvailability {
        self.statuses
            .lock()
            .get(id)
            .cloned()
            .unwrap_or(ProviderAvailability::Detecting)
    }

    fn all(&self) -> Vec<(AgentProfileId, ProviderAvailability)> {
        let mut all: Vec<_> = self
            .statuses
            .lock()
            .iter()
            .map(|(id, availability)| (id.clone(), availability.clone()))
            .collect();
        all.sort_by(|left, right| left.0.cmp(&right.0));
        all
    }

    fn refresh(&self, id: Option<&AgentProfileId>) {
        self.refreshes.lock().push(id.cloned());
    }

    fn skip(&self, id: &AgentProfileId, skipped: bool) {
        let mut statuses = self.statuses.lock();
        let mut before_skip = self.skipped.lock();
        if skipped {
            if before_skip.contains_key(id) {
                return;
            }
            let previous = statuses.insert(id.clone(), ProviderAvailability::Skipped);
            before_skip.insert(id.clone(), previous);
        } else if let Some(previous) = before_skip.remove(id) {
            match previous {
                Some(previous) => {
                    statuses.insert(id.clone(), previous);
                }
                None => {
                    statuses.remove(id);
                }
            }
        }
    }
}

/// Starts sessions in memory. `trusted` and `provider_ready` drive D1 and D2.
pub struct FakeSessionDirectory {
    pub trusted: RefCell<bool>,
    pub provider_ready: RefCell<bool>,
    sessions: RefCell<Vec<SessionSummary>>,
    pub started: RefCell<Vec<TurnRequest>>,
    pub sent: RefCell<Vec<(SessionHandle, String)>>,
    pub focused: RefCell<Vec<SessionTarget>>,
}

impl Default for FakeSessionDirectory {
    fn default() -> Self {
        Self {
            trusted: RefCell::new(true),
            provider_ready: RefCell::new(true),
            sessions: RefCell::default(),
            started: RefCell::default(),
            sent: RefCell::default(),
            focused: RefCell::default(),
        }
    }
}

impl FakeSessionDirectory {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    pub fn with_working_sessions(count: usize) -> Rc<Self> {
        let directory = Self::default();
        for index in 0..count {
            directory.sessions.borrow_mut().push(SessionSummary {
                handle: SessionHandle(format!("working-{index}").into()),
                provider: AgentProfileId::from("fake"),
                title: "working".into(),
                phase: SessionPhase::Working,
                pending_review: 0,
                finished_while_away: false,
            });
        }
        Rc::new(directory)
    }
}

impl AgentSessionDirectory for FakeSessionDirectory {
    fn start_turn(
        &self,
        request: TurnRequest,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Result<SessionHandle, StartRefused> {
        if !*self.trusted.borrow() {
            return Err(StartRefused::Restricted);
        }
        if !*self.provider_ready.borrow() {
            return Err(StartRefused::NoProviderReady);
        }
        let handle = SessionHandle(format!("fake-{}", self.sessions.borrow().len()).into());
        self.sessions.borrow_mut().push(SessionSummary {
            handle: handle.clone(),
            provider: request
                .provider
                .clone()
                .unwrap_or_else(|| AgentProfileId::from("fake")),
            title: request.text.clone().into(),
            phase: SessionPhase::WarmingUp,
            pending_review: 0,
            finished_while_away: false,
        });
        self.started.borrow_mut().push(request);
        Ok(handle)
    }

    fn default_agent(&self, _cx: &App) -> Option<AgentProfileId> {
        self.provider_ready
            .borrow()
            .then(|| AgentProfileId::from("fake"))
    }

    fn sessions(&self, _cx: &App) -> Vec<SessionSummary> {
        self.sessions.borrow().clone()
    }

    fn send_message(&self, session: &SessionHandle, text: String, _cx: &mut App) {
        self.sent.borrow_mut().push((session.clone(), text));
    }

    fn focus(&self, target: SessionTarget, _window: &mut Window, _cx: &mut App) {
        self.focused.borrow_mut().push(target);
    }

    fn phase(&self, session: &SessionHandle, _cx: &App) -> Option<SessionPhase> {
        self.sessions
            .borrow()
            .iter()
            .find(|summary| &summary.handle == session)
            .map(|summary| summary.phase.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::{
        CommandPattern, PermissionKind, ProviderStatusSource, contract_tests,
        decision_without_gate,
    };

    fn exec_request() -> PermissionRequest {
        PermissionRequest::new(
            "r1",
            "s1",
            AgentProfileId::from("fake"),
            PermissionKind::Exec {
                command: "cargo test".into(),
                argv: None,
            },
            PathBuf::from("/workspace"),
        )
    }

    #[test]
    fn fake_gate_meets_the_permission_contract() -> anyhow::Result<()> {
        futures::executor::block_on(contract_tests::permission_gate(&FakePermissionGate::default()))
    }

    #[test]
    fn fake_gate_answers_from_its_script_and_records_requests() {
        let gate = FakePermissionGate::new([PermissionDecision::AllowAlways(CommandPattern {
            argv_prefix: vec!["cargo".into(), "test".into()],
        })]);
        let decision = futures::executor::block_on(gate.decide(
            exec_request(),
            AgentMode::Agent,
            CancellationToken::new(),
        ));
        assert!(decision.allows());
        assert_eq!(gate.requests().len(), 1);
    }

    #[test]
    fn fake_gate_without_an_answer_waits_for_cancel() {
        let gate = FakePermissionGate::default();
        let cancel = CancellationToken::new();
        let mut waiting = std::pin::pin!(gate.decide(exec_request(), AgentMode::Edit, cancel.clone()));
        let waker = futures::task::noop_waker();
        let mut context = std::task::Context::from_waker(&waker);
        assert!(
            waiting.as_mut().poll(&mut context).is_pending(),
            "an unanswered request keeps waiting"
        );
        cancel.cancel();
        assert_eq!(
            futures::executor::block_on(waiting),
            PermissionDecision::Cancelled
        );
    }

    #[test]
    fn without_a_gate_adapters_deny_side_effects() {
        for kind in [
            PermissionKind::Exec {
                command: "ls".into(),
                argv: None,
            },
            PermissionKind::Edit {
                paths: vec![PathBuf::from("/workspace/a.rs")],
            },
            PermissionKind::Network {
                host: "example.com".into(),
            },
            PermissionKind::Mcp {
                server: "s".into(),
                tool: "t".into(),
            },
        ] {
            assert!(!decision_without_gate(&kind).allows(), "{kind:?}");
        }
    }

    #[test]
    fn fake_provider_status_meets_the_contract_and_undoes_skip() -> anyhow::Result<()> {
        let source = FakeProviderStatus::default();
        contract_tests::provider_status(&source)?;
        let codex = AgentProfileId::from("codex");
        source.set(
            codex.clone(),
            ProviderAvailability::Ready {
                version: Some("1.0".into()),
                account_masked: None,
            },
        );
        source.skip(&codex, true);
        source.skip(&codex, true);
        assert_eq!(source.status(&codex), ProviderAvailability::Skipped);
        source.skip(&codex, false);
        assert!(source.status(&codex).is_ready());
        assert!(
            !source
                .all()
                .iter()
                .any(|(id, _)| id.0.as_ref() == "contract.never-registered"),
            "undoing a skip of an unknown provider leaves nothing behind"
        );
        Ok(())
    }

    #[gpui::test]
    fn fake_directory_meets_the_session_directory_contract(cx: &mut gpui::TestAppContext) {
        let directory = FakeSessionDirectory::new();
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            *directory.trusted.borrow_mut() = false;
            contract_tests::session_directory_untrusted(directory.as_ref(), window, cx)
                .expect("D1");

            *directory.trusted.borrow_mut() = true;
            *directory.provider_ready.borrow_mut() = false;
            contract_tests::session_directory_without_provider(directory.as_ref(), window, cx)
                .expect("D2");

            *directory.provider_ready.borrow_mut() = true;
            let handle = directory
                .start_turn(
                    TurnRequest::new("fix it", crate::TurnOrigin::InlineAsk),
                    window,
                    cx,
                )
                .expect("trusted and ready");
            assert_eq!(directory.phase(&handle, cx), Some(SessionPhase::WarmingUp));
        });
    }
}
