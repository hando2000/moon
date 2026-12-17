use super::*;
use ui::{Button, ButtonStyle};

impl ChatView {
    pub(super) fn render_approval(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.session.read(cx);
        let approval = session.approvals.first()?;
        let id = approval.id.clone();
        let allow = id.clone();
        let always = id.clone();
        let mut context = KeyContext::new_with_defaults();
        context.add("ToolRow");
        context.add("approval");
        let enabled =
            approval.pending.always_allowed && session.agent_mode() == agent_spi::AgentMode::Agent;
        let allow_once = Button::new("allow-once", "Allow once")
            .style(ButtonStyle::PrimaryHuman)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.session
                    .update(cx, |session, cx| session.respond(&allow, true, false, cx));
            }));
        let deny = Button::new("deny", "Deny").on_click(cx.listener(move |this, _, _, cx| {
            this.session
                .update(cx, |session, cx| session.respond(&id, false, false, cx));
        }));
        let always_button = Button::new("allow-always", "Always for this command")
            .disabled(!enabled)
            .when(!enabled, |button| {
                button.tooltip(Tooltip::text(if approval.pending.always_allowed {
                    "Switch to Agent mode to remember commands."
                } else {
                    "Only simple, non-destructive commands within this project can be remembered."
                }))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if enabled {
                    this.session
                        .update(cx, |session, cx| session.respond(&always, true, true, cx));
                }
            }));
        let actions = h_flex()
            .flex_wrap()
            .gap_2()
            .child(allow_once)
            .child(deny)
            .when(
                matches!(
                    &approval.pending.request.kind,
                    agent_spi::PermissionKind::Exec { .. }
                ),
                |row| row.child(always_button),
            );
        Some(
            v_flex()
                .id(SharedString::from(approval.id.clone()))
                .key_context(context)
                .p_2()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .child(agent_icon(session.kind(), cx))
                        .child(Label::new("Waiting for permission")),
                )
                .child(div().w_full().child(approval.description()))
                .child(actions)
                .into_any_element(),
        )
    }
}
