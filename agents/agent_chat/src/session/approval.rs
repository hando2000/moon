use super::{AgentSession, AgentStore, phase::PhaseEvent};
use agent_permissions::{PendingApproval, PermissionBroker};
use agent_spi::{PermissionDecision, PermissionKind, SessionHandle};
use futures::StreamExt;
use gpui::{App, Context};
use std::sync::Arc;

pub(crate) struct Approval {
    pub id: String,
    pub pending: PendingApproval,
}

impl Approval {
    pub fn description(&self) -> String {
        match &self.pending.request.kind {
            PermissionKind::Exec { command, .. } => command.clone(),
            PermissionKind::Network { host } => format!("Connect to {host}"),
            PermissionKind::Mcp { server, tool } => format!("{server}: {tool}"),
            PermissionKind::Edit { paths } => format!(
                "Edit {}",
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            PermissionKind::Question { prompt } => prompt.clone(),
            PermissionKind::Other { title, detail } => format!("{title}: {detail}"),
            _ => "Unknown tool".to_owned(),
        }
    }
    pub fn tool(&self) -> String {
        self.pending
            .request
            .tool_use_id
            .clone()
            .unwrap_or_else(|| self.pending.request.request_id.clone())
    }
}

#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(no_json, no_register)]
struct Respond {
    session: String,
    id: String,
    allow: bool,
}

pub(crate) fn init(cx: &mut App) {
    cx.on_action(|action: &Respond, cx| {
        if let Some(session) = AgentStore::try_global(cx)
            .and_then(|store| store.read(cx).loaded_session(&action.session))
        {
            session.update(cx, |session, cx| {
                session.respond(&action.id, action.allow, false, cx)
            });
        }
    });
}

pub(crate) fn decorate(notice: &mut moon_notify::Notice, session_id: &str, tool: &str, cx: &App) {
    let Some(session) =
        AgentStore::try_global(cx).and_then(|store| store.read(cx).loaded_session(session_id))
    else {
        return;
    };
    let Some(approval) = session
        .read(cx)
        .approvals
        .iter()
        .find(|approval| approval.tool() == tool)
    else {
        return;
    };
    notice.body = Some(approval.description().into());
    for (label, allow, style) in [
        ("Allow", true, moon_notify::NoticeActionStyle::PrimaryHuman),
        ("Deny", false, moon_notify::NoticeActionStyle::Ghost),
    ] {
        notice.actions.push(moon_notify::NoticeAction {
            label: label.into(),
            style,
            keybinding_context: None,
            action: Box::new(Respond {
                session: session_id.to_owned(),
                id: approval.id.clone(),
                allow,
            }),
        });
    }
}

impl AgentSession {
    pub(super) fn approval_gate(
        &self,
        cx: &mut Context<Self>,
    ) -> Arc<dyn agent_spi::PermissionGate> {
        let (broker, requests, captures) = PermissionBroker::with_baseline_bridge();
        #[cfg(test)]
        let (broker, mut requests, captures) = (broker, requests, captures);
        #[cfg(not(test))]
        let (broker, mut requests, captures) = match broker.with_allowlist(
            &self.metadata.cwd,
            &agent_permissions::allowlist::database_path(paths::data_dir()),
        ) {
            Ok(broker) => (broker, requests, captures),
            Err(error) => {
                log::warn!("Persistent permission rules unavailable: {error}");
                PermissionBroker::with_baseline_bridge()
            }
        };
        let broker = match &self.native_sandbox {
            Some(sandbox) => broker.with_command_sandbox(sandbox.clone()),
            None => broker,
        };
        if let Some(tracker) = agent_changes::agent_changes(cx) {
            let session = agent_changes::SessionKey {
                session_id: self.metadata.id.clone().into(),
                provider: self.metadata.kind.clone(),
                label: self.metadata.title.clone().into(),
            };
            agent_permissions::run_baseline_bridge(
                captures,
                tracker,
                move |request| {
                    (session.session_id.as_ref() == request.session_id).then(|| session.clone())
                },
                cx,
            )
            .detach();
        }
        let run = self.runs_started;
        cx.spawn(async move |session, cx| {
            while let Some(pending) = requests.next().await {
                if session
                    .update(cx, |session, cx| {
                        if session.runs_started != run
                            || session.metadata.id != pending.request.session_id
                            || !session.working
                        {
                            return;
                        }
                        let approval = Approval {
                            id: uuid::Uuid::new_v4().to_string(),
                            pending,
                        };
                        let tool = approval.tool();
                        session.approvals.push(approval);
                        if matches!(session.phase, agent_spi::SessionPhase::WarmingUp) {
                            session.apply_phase_event(PhaseEvent::Started, cx);
                        }
                        session.apply_phase_event(PhaseEvent::RequestInput, cx);
                        let handle = SessionHandle(session.metadata.id.clone().into());
                        let name = session.display_name.to_string();
                        let weak = cx.weak_entity();
                        gpui::App::defer(cx, move |cx| {
                            if weak.upgrade().is_some_and(|session| {
                                session
                                    .read(cx)
                                    .approvals
                                    .iter()
                                    .any(|approval| approval.tool() == tool)
                            }) {
                                crate::notifications::approval_requested(handle, name, tool, cx);
                            }
                        });
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Arc::new(broker)
    }

    pub(crate) fn respond(&mut self, id: &str, allow: bool, always: bool, cx: &mut Context<Self>) {
        let Some(index) = self.approvals.iter().position(|approval| approval.id == id) else {
            return;
        };
        let approval = self.approvals.remove(index);
        let tool = approval.tool();
        let decision = if !allow {
            PermissionDecision::Deny { reason: None }
        } else if always
            && approval.pending.always_allowed
            && let PermissionKind::Exec { command, .. } = &approval.pending.request.kind
            && let Some(argv_prefix) = shlex::split(command)
            && !argv_prefix.is_empty()
        {
            PermissionDecision::AllowAlways(agent_spi::CommandPattern { argv_prefix })
        } else {
            PermissionDecision::AllowOnce
        };
        if approval.pending.respond(decision).is_err() {
            log::debug!("Permission request ended before the response");
        }
        crate::notifications::approval_resolved(
            SessionHandle(self.metadata.id.clone().into()),
            tool,
            cx,
        );
        if self.approvals.is_empty()
            && self.pending_questions.is_empty()
            && matches!(self.phase, agent_spi::SessionPhase::WaitingInput)
        {
            self.apply_phase_event(PhaseEvent::InputResolved, cx);
        }
        cx.notify();
    }
    pub(super) fn cancel_approvals(&mut self, cx: &mut Context<Self>) {
        for approval in self.approvals.drain(..) {
            crate::notifications::approval_resolved(
                SessionHandle(self.metadata.id.clone().into()),
                approval.tool(),
                cx,
            );
            if approval
                .pending
                .respond(PermissionDecision::Cancelled)
                .is_err()
            {
                log::debug!("Permission requester already stopped");
            }
        }
    }
}
