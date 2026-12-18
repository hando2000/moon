use super::*;
use ui::{Button, ButtonStyle};

const APPROVAL_EXPAND_KEY: &str = "approval-description";
const LONG_DESCRIPTION_CHARS: usize = 80;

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

        let description = approval.description();
        let is_exec = matches!(
            &approval.pending.request.kind,
            agent_spi::PermissionKind::Exec { .. }
        );
        let is_long = description.chars().count() >= LONG_DESCRIPTION_CHARS;
        let expanded = self.expanded_rows.contains(APPROVAL_EXPAND_KEY);
        let colors = cx.theme().colors();
        let moon = cx.theme().moon();

        let description_block = {
            let mut body = div()
                .id("approval-description")
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .when(is_exec, |this| this.font_buffer(cx))
                .text_size(px(12.))
                .text_color(colors.text_muted)
                .child(description.clone());
            if is_long && !expanded {
                body = body.line_clamp(2).truncate();
            } else if is_long {
                body = body.max_h(px(160.)).overflow_y_scroll();
            } else {
                body = body.truncate();
            }
            if is_long {
                body = body.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                    if !this.expanded_rows.remove(APPROVAL_EXPAND_KEY) {
                        this.expanded_rows
                            .insert(APPROVAL_EXPAND_KEY.to_string());
                    }
                    cx.notify();
                }));
            }
            body
        };

        Some(
            v_flex()
                .id(SharedString::from(approval.id.clone()))
                .key_context(context)
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .p_2()
                .gap_2()
                .rounded(px(6.))
                .bg(moon.accent_agent_subtle)
                .border_1()
                .border_color(moon.accent_agent)
                .child(
                    h_flex()
                        .gap_2()
                        .min_w_0()
                        .child(agent_icon(session.kind(), cx))
                        .child(Label::new("Waiting for permission")),
                )
                .child(description_block)
                .when(is_long, |this| {
                    this.child(
                        Label::new(if expanded {
                            "Show less"
                        } else {
                            "Show full command"
                        })
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                    )
                })
                .child(actions)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn long_cli_threshold_covers_200_char_commands() {
        assert!(super::LONG_DESCRIPTION_CHARS < 200);
    }
}
