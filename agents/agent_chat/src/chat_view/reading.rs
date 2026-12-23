use super::*;

impl ChatView {
    /// Shows an old chat without starting its agent or giving it a tab.
    pub(crate) fn reading(mut self) -> Self {
        self.reading = true;
        self.docked = true;
        self
    }

    pub(super) fn leave_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.this.upgrade() else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    crate::chat_panel::keep_chat(workspace, view, window, cx)
                })
                .log_err();
        });
    }

    /// Says so when the project has moved to another branch since the chat's last message.
    pub(super) fn render_reading_notice(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.reading {
            return None;
        }
        let chat_branch = self.session.read(cx).metadata().branch.clone()?;
        let branch = current_branch(&self.project, cx)?;
        if branch == chat_branch {
            return None;
        }
        let colors = cx.theme().colors();
        let store = self.store.clone();
        let workspace = self.workspace.clone();
        let id: SharedString = self.session.read(cx).metadata().id.clone().into();
        Some(
            h_flex()
                .mb(px(8.))
                .gap(px(8.))
                .text_size(ui(12.))
                .text_color(colors.text_muted)
                .child(div().flex_1().min_w_0().child(ui_text::text!(
                    "This chat was on {chat_branch}. You're on {branch} now.",
                    chat_branch = chat_branch,
                    branch = branch
                )))
                .child(
                    scene::SceneButton::new(
                        "agent-reading-fork",
                        ui_text::text!("Fork"),
                        scene::SceneButtonStyle::Ghost,
                    )
                    .tooltip(ui_text::text!(
                        "Continue in a copy and keep this chat as it is"
                    ))
                    .on_click(Some(Rc::new(move |window, cx| {
                        crate::history::fork_chat(
                            id.clone(),
                            store.clone(),
                            workspace.clone(),
                            window,
                            cx,
                        );
                    }))),
                )
                .into_any_element(),
        )
    }
}
