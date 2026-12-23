use gpui::{FontWeight, IntoElement, ParentElement, Role, Styled};
use ui::prelude::*;

#[derive(IntoElement)]
pub struct SettingsSectionHeader {
    label: SharedString,
    description: Option<SharedString>,
}

impl SettingsSectionHeader {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            description: None,
        }
    }

    pub fn description(mut self, description: Option<SharedString>) -> Self {
        self.description = description;
        self
    }
}

impl RenderOnce for SettingsSectionHeader {
    fn render(self, _: &mut Window, _cx: &mut App) -> impl IntoElement {
        let label_text = self.label.clone();
        let label = Label::new(self.label).size(LabelSize::Small);
        let label = if self.description.is_some() {
            label.weight(FontWeight::SEMIBOLD)
        } else {
            label.color(Color::Muted)
        };

        v_flex()
            .id(label_text.clone())
            .role(Role::Heading)
            .aria_level(2)
            .aria_label(label_text)
            .w_full()
            .pb(px(8.))
            .child(label)
            .children(self.description.map(|description| {
                Label::new(description)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            }))
    }
}
