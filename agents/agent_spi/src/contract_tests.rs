//! Contract tests for the v1 interfaces (03 §1.5). Each takes the interface, not an
//! implementation, so the fakes and the real implementations (G08, G16, G26, G27) run the
//! same checks.

use std::{path::PathBuf, pin::pin, task::Poll};

use anyhow::{Result, ensure};
use gpui::{App, Window};

use crate::{
    AgentMode, AgentProfileId, AgentSessionDirectory, CancellationToken, PermissionDecision,
    PermissionGate, PermissionKind, PermissionRequest, ProviderAvailability,
    ProviderStatusSource, SessionHandle, StartRefused, TurnOrigin, TurnRequest,
};

fn request(kind: PermissionKind) -> PermissionRequest {
    PermissionRequest::new(
        "contract-request",
        "contract-session",
        AgentProfileId::from("contract"),
        kind,
        PathBuf::from("/workspace"),
    )
}

/// Polls `future` once; `None` while it still waits.
async fn poll_once<F: std::future::Future>(mut future: std::pin::Pin<&mut F>) -> Option<F::Output> {
    futures::future::poll_fn(|cx| {
        Poll::Ready(match future.as_mut().poll(cx) {
            Poll::Ready(output) => Some(output),
            Poll::Pending => None,
        })
    })
    .await
}

/// 03 §2.1. P1: a request that needs a person keeps waiting until `cancel`, then ends as
/// `Cancelled`; time alone never allows it. P2: an edit is never answered with `AllowAlways`.
pub async fn permission_gate(gate: &dyn PermissionGate) -> Result<()> {
    let cancel = CancellationToken::new();
    let exec = request(PermissionKind::Exec {
        command: "cargo publish".into(),
        argv: None,
    });
    let mut waiting = pin!(gate.decide(exec, AgentMode::Ask, cancel.clone()));
    let first = poll_once(waiting.as_mut()).await;
    ensure!(
        first.is_none(),
        "P1: an Ask-mode command must wait for a person, got {first:?}"
    );
    cancel.cancel();
    let decision = waiting.await;
    ensure!(
        decision == PermissionDecision::Cancelled,
        "P1: cancelling a waiting request must give Cancelled, got {decision:?}"
    );

    for mode in [AgentMode::Ask, AgentMode::Edit, AgentMode::Agent] {
        let cancel = CancellationToken::new();
        let edit = request(PermissionKind::Edit {
            paths: vec![PathBuf::from("/workspace/src/lib.rs")],
        });
        let mut deciding = pin!(gate.decide(edit, mode, cancel.clone()));
        let decision = match poll_once(deciding.as_mut()).await {
            Some(decision) => decision,
            None => {
                cancel.cancel();
                deciding.await
            }
        };
        ensure!(
            !matches!(decision, PermissionDecision::AllowAlways(_)),
            "P2: AllowAlways for an edit in {mode:?}"
        );
    }
    Ok(())
}

/// 03 §2.3. S2: `status` answers at once, `Detecting` for a provider nobody probed. S3: `skip`
/// shows `Skipped` and undoing it brings back what was there, even after skipping twice.
pub fn provider_status(source: &dyn ProviderStatusSource) -> Result<()> {
    let unknown = AgentProfileId::from("contract.never-registered");
    ensure!(
        source.status(&unknown) == ProviderAvailability::Detecting,
        "S2: an unprobed provider must be Detecting"
    );
    source.skip(&unknown, true);
    ensure!(
        source.status(&unknown) == ProviderAvailability::Skipped,
        "S3: a skipped provider must show Skipped"
    );
    source.skip(&unknown, true);
    source.skip(&unknown, false);
    ensure!(
        source.status(&unknown) == ProviderAvailability::Detecting,
        "S3: undoing skip must bring back the previous status"
    );
    Ok(())
}

/// 03 §2.5, D1: call with a directory whose worktree is not trusted. It refuses with
/// `Restricted` and creates no session.
pub fn session_directory_untrusted(
    directory: &dyn AgentSessionDirectory,
    window: &mut Window,
    cx: &mut App,
) -> Result<()> {
    let before = directory.sessions(cx).len();
    let result = directory.start_turn(TurnRequest::new("contract", TurnOrigin::Orbit), window, cx);
    ensure!(
        result == Err(StartRefused::Restricted),
        "D1: an untrusted worktree must be refused, got {result:?}"
    );
    ensure!(
        directory.sessions(cx).len() == before,
        "D1: a refused turn must not create a session"
    );
    Ok(())
}

/// 03 §2.5, D2: call with a trusted directory that has no ready provider.
pub fn session_directory_without_provider(
    directory: &dyn AgentSessionDirectory,
    window: &mut Window,
    cx: &mut App,
) -> Result<()> {
    let before = directory.sessions(cx).len();
    let result =
        directory.start_turn(TurnRequest::new("contract", TurnOrigin::MoonBar), window, cx);
    ensure!(
        result == Err(StartRefused::NoProviderReady),
        "D2: no ready provider must refuse with NoProviderReady, got {result:?}"
    );
    ensure!(
        directory.sessions(cx).len() == before,
        "D2: a refused turn must not create a session"
    );
    ensure!(
        directory
            .phase(&SessionHandle("contract.unknown".into()), cx)
            .is_none(),
        "an unknown session has no phase"
    );
    Ok(())
}
