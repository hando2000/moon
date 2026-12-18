use crate::{EmptyState, KeyBinding, prelude::*};
use gpui::{ClickEvent, FocusHandle};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct ProjectEmptyState {
    label: SharedString,
    focus_handle: FocusHandle,
    open_project_key_binding: KeyBinding,
    on_open_project: Option<ClickHandler>,
    on_clone_repo: Option<ClickHandler>,
}

impl ProjectEmptyState {
    pub fn new(
        label: impl Into<SharedString>,
        focus_handle: FocusHandle,
        open_project_key_binding: KeyBinding,
    ) -> Self {
        Self {
            label: label.into(),
            focus_handle,
            open_project_key_binding,
            on_open_project: None,
            on_clone_repo: None,
        }
    }

    pub fn on_open_project(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_project = Some(Box::new(handler));
        self
    }

    pub fn on_clone_repo(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_clone_repo = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for ProjectEmptyState {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let id = SharedString::from(format!("empty-state-{}", self.label));
        let open = Button::new("open_project", ui_text::text!("Open folder"))
            .style(ButtonStyle::PrimaryHuman)
            .key_binding(self.open_project_key_binding)
            .when_some(self.on_open_project, |button, handler| {
                button.on_click(handler)
            });
        let clone = self.on_clone_repo.map(|handler| {
            Button::new("clone_repo", ui_text::text!("Clone repository"))
                .style(ButtonStyle::Transparent)
                .on_click(handler)
        });

        div()
            .id(id)
            .size_full()
            .track_focus(&self.focus_handle)
            .child(
                EmptyState::new(ui_text::text!(
                    id = "empty.files.no_folder.title",
                    "No sky to map"
                ))
                .subtitle(ui_text::text!(
                    id = "empty.files.no_folder.sub",
                    "Open a folder to see its files here. ⌘O"
                ))
                .action(v_flex().gap_1().items_center().child(open).children(clone)),
            )
    }
}
