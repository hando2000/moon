use super::*;
use crate::agent_panel::open_agent_chat_settings;
use agent_permissions::{capability::ApprovalReason, protected_paths::ProtectedPath};
use agent_spi::PermissionKind;

const APPROVAL_EXPAND_KEY: &str = "approval-description";
const LONG_DESCRIPTION_CHARS: usize = 80;
const ALWAYS_ALLOW_LABEL_WORDS: usize = 2;

/// The short name on the "Always allow" button; the rule itself is still decided by
/// `AgentSession::respond`.
pub(super) fn always_allow_label(command: &str) -> String {
    let words = shlex::split(command).unwrap_or_default();
    words
        .iter()
        .take(ALWAYS_ALLOW_LABEL_WORDS)
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn approval_title(kind: &PermissionKind) -> (IconName, SharedString, String) {
    match kind {
        PermissionKind::Exec { command, .. } => (
            IconName::AgentTerminal,
            ui_text::text!("Run"),
            always_allow_label(command),
        ),
        PermissionKind::Edit { paths } => (
            IconName::AgentPen,
            ui_text::text!("Edit"),
            match paths.as_slice() {
                [path] => path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string()),
                paths => ui_text::text!("{count} files", count = paths.len()).to_string(),
            },
        ),
        PermissionKind::Network { host } => (
            IconName::ToolWeb,
            ui_text::text!("Connect to"),
            host.clone(),
        ),
        PermissionKind::Mcp { server, tool } => (
            IconName::AgentWidget,
            ui_text::text!("Call"),
            format!("{server}: {tool}"),
        ),
        PermissionKind::Question { .. } => (
            IconName::AgentChatRoundLine,
            ui_text::text!("Question"),
            String::new(),
        ),
        PermissionKind::Other { title, .. } => {
            (IconName::Code, title.clone().into(), String::new())
        }
        _ => (
            IconName::Code,
            ui_text::text!("Unknown tool"),
            String::new(),
        ),
    }
}

/// What approving would do, in literal words. The second value marks what cannot be undone.
pub(super) fn approval_reason(
    why: ApprovalReason,
    protected: Option<ProtectedPath>,
) -> (SharedString, bool) {
    match why {
        ApprovalReason::ProtectedPath => (
            match protected {
                Some(ProtectedPath::Git) => ui_text::text!(
                    "Protected path. Git runs hooks and reads its configuration from here, so edits ask every time."
                ),
                Some(ProtectedPath::AgentSettings) => ui_text::text!(
                    "Protected path. Editors and agents take their settings from here, so edits ask every time."
                ),
                Some(ProtectedPath::Build) | None => ui_text::text!(
                    "Protected file. Build tools run or read it on the next build or check, so edits ask every time."
                ),
            },
            false,
        ),
        ApprovalReason::ProtectedPathEdited => (
            ui_text::text!(
                "A protected file changed since you allowed this command, so it may run something new."
            ),
            false,
        ),
        ApprovalReason::NeedsNetwork => (
            ui_text::text!("This needs the network. Data it sends can't be taken back."),
            true,
        ),
        ApprovalReason::Destructive => (
            ui_text::text!("This deletes or overwrites files or processes. It can't be undone."),
            true,
        ),
        ApprovalReason::NotContainable => (
            ui_text::text!(
                "Moon can't tell what this command does, so it doesn't run without asking."
            ),
            false,
        ),
        ApprovalReason::OutsideSandbox => (
            ui_text::text!(
                "The agent asked to run this outside the sandbox, with your full access."
            ),
            true,
        ),
        ApprovalReason::SandboxUnavailable => (
            ui_text::text!(
                "This runs with your full access. Build scripts and proc macros in this project run too."
            ),
            false,
        ),
    }
}

impl ChatView {
    pub(super) fn respond_to_approval(
        &mut self,
        choice: scene::ApprovalChoice,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self
            .session
            .read(cx)
            .approvals
            .first()
            .map(|approval| approval.id.clone())
        else {
            return;
        };
        let (allow, always) = match choice {
            scene::ApprovalChoice::AllowOnce => (true, false),
            scene::ApprovalChoice::AlwaysAllow => (true, true),
            scene::ApprovalChoice::Deny => (false, false),
        };
        if always && !self.always_allow_enabled(cx) {
            return;
        }
        self.expanded_rows.remove(APPROVAL_EXPAND_KEY);
        self.session
            .update(cx, |session, cx| session.respond(&id, allow, always, cx));
    }

    fn always_allow_enabled(&self, cx: &App) -> bool {
        let session = self.session.read(cx);
        session.approvals.first().is_some_and(|approval| {
            approval.pending.always_allowed && session.agent_mode() == agent_spi::AgentMode::Agent
        })
    }

    pub(super) fn allow_once(
        &mut self,
        _: &moon_actions::agent::AllowOnce,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.respond_to_approval(scene::ApprovalChoice::AllowOnce, cx);
    }

    pub(super) fn allow_always(
        &mut self,
        _: &moon_actions::agent::AllowAlways,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.respond_to_approval(scene::ApprovalChoice::AlwaysAllow, cx);
    }

    pub(super) fn deny(
        &mut self,
        _: &moon_actions::agent::Deny,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.respond_to_approval(scene::ApprovalChoice::Deny, cx);
    }

    pub(super) fn render_approval(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.session.read(cx);
        let approval = session.approvals.first()?;
        let kind = &approval.pending.request.kind;
        let (icon_name, verb, target) = approval_title(kind);
        let command_label = match kind {
            PermissionKind::Exec { command, .. } => Some(always_allow_label(command)),
            _ => None,
        };
        let always_enabled = self.always_allow_enabled(cx);
        let disabled_reason = if approval.pending.always_allowed {
            ui_text::text!("Switch to Agent mode to remember commands.")
        } else {
            ui_text::text!(
                "Only simple, non-destructive commands within this project can be remembered."
            )
        };
        let description = approval.description();
        let is_long = description.chars().count() >= LONG_DESCRIPTION_CHARS;
        let expanded = self.expanded_rows.contains(APPROVAL_EXPAND_KEY);
        let detail = {
            let mut body = div()
                .id("approval-description")
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .child(description);
            if is_long && !expanded {
                body = body.line_clamp(2);
            } else if is_long {
                body = body.max_h(px(160.)).overflow_y_scroll();
            }
            if is_long {
                body = body
                    .cursor_pointer()
                    .tooltip(Tooltip::text(if expanded {
                        ui_text::text!("Show less")
                    } else {
                        ui_text::text!("Show full command")
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.expanded_rows.remove(APPROVAL_EXPAND_KEY) {
                            this.expanded_rows.insert(APPROVAL_EXPAND_KEY.to_string());
                        }
                        cx.notify();
                    }));
            }
            body
        };
        let view = cx.entity().downgrade();
        let why = approval.pending.why;
        let mut command_label = command_label;
        // A rule for these would never apply, so it is not offered.
        if why.is_some_and(|why| why != ApprovalReason::ProtectedPathEdited) {
            command_label = None;
        }
        let sandbox_unavailable = why == Some(ApprovalReason::SandboxUnavailable);
        let sandbox_turned_off = agent_pieces::NativeAgentSettingsContent::get(cx)
            .is_some_and(|settings| !settings.sandboxes_commands());
        Some(
            v_flex()
                .w_full()
                .mb(px(8.))
                .gap(px(8.))
                .when(sandbox_unavailable, |this| {
                    this.child(
                        scene::ProviderCallout::new(
                            "agent-sandbox-unavailable",
                            scene::CalloutTone::Warning,
                            if sandbox_turned_off {
                                ui_text::text!("The sandbox is turned off in Settings.")
                            } else {
                                ui_text::text!("The sandbox isn't available on this computer.")
                            },
                            ui_text::text!(
                                "Commands run with your full access, so Moon asks every time. Your saved \"always allow\" rules are paused."
                            ),
                        )
                        .action(scene::CalloutAction {
                            id: "open-sandbox-settings",
                            label: ui_text::text!("Open settings"),
                            style: scene::SceneButtonStyle::Secondary,
                            on_click: Some(std::rc::Rc::new(|window, cx| {
                                open_agent_chat_settings(window, cx);
                            })),
                        }),
                    )
                })
                .child(
                    scene::ApprovalRow::new(
                        SharedString::from(approval.id.clone()),
                        icon_name,
                        verb,
                        scene::approval_buttons(command_label.as_deref(), always_enabled),
                    )
                    .target(target)
                    .detail(detail)
                    .when_some(why, |this, why| {
                        let (reason, irreversible) =
                            approval_reason(why, approval.pending.protected);
                        this.reason(reason, irreversible)
                    })
                    .disabled_reason(disabled_reason)
                    .on_choice(move |choice, _window, cx| {
                        view.update(cx, |this, cx| this.respond_to_approval(choice, cx))
                            .log_err();
                    }),
                )
                .into_any_element(),
        )
    }

    pub(super) fn changes_summary(&self, cx: &App) -> scene::ChangesSummary {
        let Some(tracker) = agent_changes::agent_changes(cx) else {
            return scene::ChangesSummary::default();
        };
        let session_id = self.session.read(cx).metadata().id.clone();
        scene::ChangesSummary::from_hunks(
            tracker
                .read(cx)
                .hunks(agent_changes::HunkFilter::PendingOnly, cx)
                .into_iter()
                .filter(|hunk| {
                    hunk.session.session_id.as_ref() == session_id.as_str()
                        && matches!(hunk.status, agent_changes::HunkStatus::Pending)
                })
                .map(|hunk| {
                    (
                        SharedString::from(hunk.path.path.as_unix_str().to_string()),
                        hunk.additions,
                        hunk.deletions,
                    )
                }),
        )
    }

    pub(super) fn pending_change_count(&self, cx: &App) -> usize {
        let Some(tracker) = agent_changes::agent_changes(cx) else {
            return 0;
        };
        let session_id = self.session.read(cx).metadata().id.clone();
        tracker
            .read(cx)
            .hunks(agent_changes::HunkFilter::PendingOnly, cx)
            .into_iter()
            .filter(|hunk| {
                hunk.session.session_id.as_ref() == session_id.as_str()
                    && matches!(hunk.status, agent_changes::HunkStatus::Pending)
            })
            .count()
    }

    #[cfg(test)]
    pub(super) fn render_changes_card_is_hidden(&self, cx: &App) -> bool {
        self.subagent.is_some() || self.changes_summary(cx).is_empty()
    }

    pub(super) fn render_changes_card(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.subagent.is_some() {
            return None;
        }
        let summary = self.changes_summary(cx);
        if summary.is_empty() {
            return None;
        }
        let session_id = self.session.read(cx).metadata().id.to_string();
        Some(
            div()
                .w_full()
                .mb(px(8.))
                .child(scene::ChangesCard::new(summary).on_review(std::rc::Rc::new(
                    move |window, cx| {
                        window.dispatch_action(
                            Box::new(moon_actions::agent_review::OpenReview {
                                session_id: Some(session_id.clone()),
                            }),
                            cx,
                        );
                    },
                )))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn long_cli_threshold_covers_200_char_commands() {
        assert!(LONG_DESCRIPTION_CHARS < 200);
    }

    #[test]
    fn always_allow_label_names_the_program_and_subcommand() {
        assert_eq!(always_allow_label("cargo fmt --all"), "cargo fmt");
        assert_eq!(always_allow_label("ls"), "ls");
        assert_eq!(always_allow_label("'my tool' run now"), "my tool run");
        assert_eq!(always_allow_label("echo \"unterminated"), "");
    }

    #[test]
    fn approval_title_is_a_verb_and_a_short_target() {
        let (_, verb, target) = approval_title(&PermissionKind::Exec {
            command: "cargo fmt --all".into(),
            argv: None,
        });
        assert_eq!((verb.as_ref(), target.as_str()), ("Run", "cargo fmt"));
        let (_, verb, target) = approval_title(&PermissionKind::Edit {
            paths: vec![PathBuf::from("/project/src/client.rs")],
        });
        assert_eq!((verb.as_ref(), target.as_str()), ("Edit", "client.rs"));
        let (_, verb, target) = approval_title(&PermissionKind::Edit {
            paths: vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")],
        });
        assert_eq!((verb.as_ref(), target.as_str()), ("Edit", "2 files"));
    }
}
