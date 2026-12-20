use gpui::AnyElement;

use crate::prelude::*;
use crate::{LinkText, PhaseLoader};

/// What a 32px shell banner under the title bar reports (spec 11 §4, "Banner shell").
#[derive(Clone, Debug, PartialEq)]
pub enum ShellBannerKind {
    Restricted,
    Reconnecting { host: SharedString },
}

#[derive(IntoElement)]
pub struct ShellBanner {
    kind: ShellBannerKind,
    actions: Vec<AnyElement>,
    phase: Option<f32>,
}

impl ShellBanner {
    pub fn new(kind: ShellBannerKind) -> Self {
        Self {
            kind,
            actions: Vec::new(),
            phase: None,
        }
    }

    /// The banner's message text (used by the element and by tests).
    pub fn message(&self) -> String {
        match &self.kind {
            ShellBannerKind::Restricted => {
                "Restricted mode: agents, tasks and extensions are off for this folder.".to_string()
            }
            ShellBannerKind::Reconnecting { host } => format!("Reconnecting to {host}…"),
        }
    }

    /// Adds a right-aligned action, normally a `ui::LinkText`.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }

    /// Pins the reconnecting loader's frame (previews/goldens). Passed to PhaseLoader::phase_override.
    pub fn phase(mut self, phase: f32) -> Self {
        self.phase = Some(phase);
        self
    }
}

impl RenderOnce for ShellBanner {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let status = cx.theme().status();
        let (background, icon_name, icon_color) = match &self.kind {
            ShellBannerKind::Restricted => (
                status.warning_background.opacity(0.35),
                IconName::Warning,
                status.warning,
            ),
            ShellBannerKind::Reconnecting { .. } => (
                status.error_background.opacity(0.35),
                IconName::Disconnected,
                status.error,
            ),
        };
        let reconnecting = matches!(self.kind, ShellBannerKind::Reconnecting { .. });
        let message = self.message();

        h_flex()
            .h(px(32.0))
            .w_full()
            .px(px(12.0))
            .gap(px(8.0))
            .rounded(px(6.0))
            .bg(background)
            .child(
                Icon::new(icon_name)
                    .size(IconSize::Small)
                    .color(Color::Custom(icon_color)),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(cx.theme().colors().text)
                    .child(message),
            )
            .when(reconnecting, |this| {
                let loader = PhaseLoader::new("shell-banner-reconnecting").size(px(12.0));
                this.child(match self.phase {
                    Some(phase) => loader.phase_override(phase),
                    None => loader,
                })
            })
            .child(div().flex_1())
            .child(h_flex().gap(px(12.0)).children(self.actions))
    }
}

/// Preview with fixed data for the visual test: both banners stacked with 16px gap, each with its
/// actions as `ui::LinkText` (no click handlers), loader phase pinned at 0.25, host "dev-box".
pub fn shell_banner_preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(16.0))
        .child(
            ShellBanner::new(ShellBannerKind::Restricted)
                .action(LinkText::new("shell-banner-trust-folder", "Trust folder"))
                .action(LinkText::new("shell-banner-learn-more", "Learn more")),
        )
        .child(
            ShellBanner::new(ShellBannerKind::Reconnecting {
                host: "dev-box".into(),
            })
            .phase(0.25)
            .action(LinkText::new("shell-banner-reconnect-now", "Reconnect now")),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricted_message_matches_banner_copy() {
        let banner = ShellBanner::new(ShellBannerKind::Restricted);
        assert_eq!(
            banner.message(),
            "Restricted mode: agents, tasks and extensions are off for this folder."
        );
    }

    #[test]
    fn reconnecting_message_substitutes_the_host() {
        let banner = ShellBanner::new(ShellBannerKind::Reconnecting {
            host: "dev-box".into(),
        });
        assert_eq!(banner.message(), "Reconnecting to dev-box…");
    }
}
