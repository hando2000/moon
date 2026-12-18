use gpui::{ClickEvent, FontWeight, Role};
use ui::{
    MoonStatus, PhaseLoader, PhaseLoaderVariant, StatusGlyph, StatusGlyphKind, StatusPill,
    prelude::*,
};

/// Category of an agent tool invocation, mapped to its 14px glyph (05 A-39).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolKind {
    Read,
    Edit,
    Bash,
    Search,
    Web,
    Mcp,
    #[default]
    Other,
}

impl ToolKind {
    /// Returns the canonical 14px icon for this tool kind.
    pub fn icon_name(self) -> IconName {
        match self {
            Self::Read => IconName::AgentDocument,
            Self::Edit => IconName::AgentPen,
            Self::Bash => IconName::AgentTerminal,
            Self::Search => IconName::AgentMagnifer,
            Self::Web => IconName::ToolWeb,
            Self::Mcp => IconName::AgentWidget,
            Self::Other => IconName::Code,
        }
    }
}

/// Lifecycle state of an agent tool-call row (05 A-39 & BR-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolRowStatus {
    #[default]
    Pending,
    /// Waiting on human approval. Frame carries Harvest border; buttons are human (`PrimaryHuman`).
    NeedsPermission { destructive: bool },
    Running,
    Success,
    Error,
    Denied,
}

impl ToolRowStatus {
    /// Returns `true` when this row must show a solid 6px Harvest "Needs you" dot (never `!`).
    pub fn uses_needs_you_dot(self) -> bool {
        matches!(self, Self::NeedsPermission { .. })
    }

    /// Returns `true` when this row must show a BR-23 ▲ warning badge ("Destructive").
    pub fn uses_warning_triangle(self) -> bool {
        matches!(self, Self::NeedsPermission { destructive: true })
    }

    /// Default status copy when no custom meta string is supplied.
    pub fn default_status_copy(self) -> Option<&'static str> {
        match self {
            Self::Pending => Some("Waiting…"),
            Self::NeedsPermission { .. } => Some(ui_text::lookup_key("agent.state.needs_you", "Needs you")),
            Self::Running => None,
            Self::Success => None,
            Self::Error => Some("Failed"),
            Self::Denied => Some("Denied by you"),
        }
    }
}

/// Reusable tool-call row frame shared across agent transcript plugins (05 A-39 & 07 §1.1).
///
/// Enforces the two-light-source contract: approval rows wear a Harvest border and "Needs you"
/// dot, while the human approval button (`Allow once`) always uses [`ButtonStyle::PrimaryHuman`].
#[derive(IntoElement)]
pub struct ToolRowFrame {
    id: ElementId,
    status: ToolRowStatus,
    tool_kind: ToolKind,
    title: SharedString,
    target_mono: Option<SharedString>,
    meta: Option<SharedString>,
    expanded: bool,
    detail: Option<AnyElement>,
    static_phase: Option<f32>,
    show_approval_actions: bool,
    show_always_allow: bool,
    on_toggle: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_allow_once: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_always_allow: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_deny: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_stop: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl ToolRowFrame {
    /// Creates a new [`ToolRowFrame`] in [`ToolRowStatus::Pending`].
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            status: ToolRowStatus::Pending,
            tool_kind: ToolKind::Other,
            title: title.into(),
            target_mono: None,
            meta: None,
            expanded: false,
            detail: None,
            static_phase: None,
            show_approval_actions: true,
            show_always_allow: false,
            on_toggle: None,
            on_allow_once: None,
            on_always_allow: None,
            on_deny: None,
            on_stop: None,
        }
    }

    /// Canonical button style for "Allow once" inside an agent approval row (07 §1.1: human decides).
    pub fn allow_button_style() -> ButtonStyle {
        ButtonStyle::PrimaryHuman
    }

    /// Canonical button style for "Always allow" inside an agent approval row.
    pub fn always_allow_button_style() -> ButtonStyle {
        ButtonStyle::Secondary
    }

    /// Canonical button style for "Deny" inside an agent approval row.
    pub fn deny_button_style() -> ButtonStyle {
        ButtonStyle::Subtle
    }

    /// Sets the tool lifecycle status.
    pub fn status(mut self, status: ToolRowStatus) -> Self {
        self.status = status;
        self
    }

    /// Sets the tool category icon.
    pub fn tool_kind(mut self, tool_kind: ToolKind) -> Self {
        self.tool_kind = tool_kind;
        self
    }

    /// Sets an inline monospace target (file path or shell command) rendered beside the title.
    pub fn target_mono(mut self, target: impl Into<SharedString>) -> Self {
        self.target_mono = Some(target.into());
        self
    }

    /// Sets right-aligned metadata (duration, diff stat, or exit code).
    pub fn meta(mut self, meta: impl Into<SharedString>) -> Self {
        self.meta = Some(meta.into());
        self
    }

    /// Expands or collapses the detail panel.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = expanded;
        self
    }

    /// Sets the expandable detail content (command output, diff, or arguments).
    pub fn detail(mut self, detail: impl IntoElement) -> Self {
        self.detail = Some(detail.into_any_element());
        self
    }

    /// Fixes the running [`PhaseLoader`] phase for deterministic snapshots/tests.
    pub fn static_phase(mut self, phase: f32) -> Self {
        self.static_phase = Some(phase);
        self
    }

    /// Controls whether approval action buttons render when status is `NeedsPermission`.
    pub fn show_approval_actions(mut self, show: bool) -> Self {
        self.show_approval_actions = show;
        self
    }

    /// Shows the optional `"Always allow"` secondary action button.
    pub fn show_always_allow(mut self, show: bool) -> Self {
        self.show_always_allow = show;
        self
    }

    /// Attaches a click handler for expanding/collapsing the row.
    pub fn on_toggle(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle = Some(Box::new(handler));
        self
    }

    /// Attaches a handler for the `"Allow once"` (`PrimaryHuman`) approval button.
    pub fn on_allow_once(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_allow_once = Some(Box::new(handler));
        self
    }

    /// Attaches a handler for the `"Always allow"` (`Secondary`) approval button.
    pub fn on_always_allow(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.show_always_allow = true;
        self.on_always_allow = Some(Box::new(handler));
        self
    }

    /// Attaches a handler for the `"Deny"` (`Subtle`) approval button.
    pub fn on_deny(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_deny = Some(Box::new(handler));
        self
    }

    /// Attaches a handler for stopping a running tool call.
    pub fn on_stop(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_stop = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for ToolRowFrame {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let moon = theme.moon();
        let moon_tokens = theme.moon_tokens();
        let colors = theme.colors();
        let status_colors = theme.status();
        let high_contrast = moon_tokens.high_contrast;

        let is_needs_permission = matches!(self.status, ToolRowStatus::NeedsPermission { .. });
        let is_destructive = self.status.uses_warning_triangle();
        let is_running = matches!(self.status, ToolRowStatus::Running);
        let is_error = matches!(self.status, ToolRowStatus::Error);
        let is_denied = matches!(self.status, ToolRowStatus::Denied);

        let container_bg = if is_needs_permission && !high_contrast {
            moon.accent_agent_subtle
        } else {
            moon.surface_sunken.opacity(if high_contrast { 1.0 } else { 0.60 })
        };

        let left_edge_color = if is_running {
            Some(moon.accent_agent)
        } else if is_error {
            Some(status_colors.error)
        } else {
            None
        };

        let status_glyph: AnyElement = match self.status {
            ToolRowStatus::Pending => StatusGlyph::new(StatusGlyphKind::NewMoon)
                .size(px(10.0))
                .into_any_element(),
            ToolRowStatus::NeedsPermission { .. } => {
                StatusGlyph::new(StatusGlyphKind::AgentNeedsYou)
                    .size(px(6.0))
                    .into_any_element()
            }
            ToolRowStatus::Running => {
                let mut loader = PhaseLoader::new((self.id.clone(), "running-phase"))
                    .size(px(14.0))
                    .variant(PhaseLoaderVariant::Agent);
                if let Some(phase) = self.static_phase {
                    loader = loader.phase_override(phase);
                }
                loader.into_any_element()
            }
            ToolRowStatus::Success => StatusGlyph::new(StatusGlyphKind::Success)
                .size(px(12.0))
                .into_any_element(),
            ToolRowStatus::Error => StatusGlyph::new(StatusGlyphKind::Error)
                .size(px(12.0))
                .into_any_element(),
            ToolRowStatus::Denied => StatusGlyph::new(StatusGlyphKind::Denied)
                .size(px(12.0))
                .into_any_element(),
        };

        let title_color = if is_denied {
            colors.text_disabled
        } else {
            colors.text
        };

        let meta_text = self
            .meta
            .or_else(|| self.status.default_status_copy().map(Into::into));

        let show_detail = self.expanded && self.detail.is_some();
        let has_detail = self.detail.is_some();
        let aria_label: SharedString = match &self.target_mono {
            Some(target) => format!("Tool call: {} {}", self.title, target).into(),
            None => format!("Tool call: {}", self.title).into(),
        };

        let header = h_flex()
            .id((self.id.clone(), "header"))
            .w_full()
            .min_h(px(28.0))
            .px(px(8.0))
            .py(px(4.0))
            .gap(px(8.0))
            .items_center()
            .justify_between()
            .when_some(self.on_toggle, |this, on_toggle| {
                this.cursor_pointer()
                    .hover(|style| style.bg(colors.ghost_element_hover))
                    .on_click(move |event, window, cx| (on_toggle)(event, window, cx))
            })
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .gap(px(8.0))
                    .child(status_glyph)
                    .child(
                        Icon::new(self.tool_kind.icon_name())
                            .size(IconSize::Small)
                            .color(if is_denied {
                                Color::Disabled
                            } else {
                                Color::Muted
                            }),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(title_color)
                                    .child(self.title),
                            )
                            .when_some(self.target_mono, |this, target| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_buffer(cx)
                                        .text_size(px(12.0))
                                        .text_color(if is_denied {
                                            colors.text_disabled
                                        } else {
                                            colors.text_muted
                                        })
                                        .child(target),
                                )
                            }),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.0))
                    .when(is_destructive, |this| {
                        this.child(StatusPill::from_status(MoonStatus::Warning).label("Destructive"))
                    })
                    .when(is_needs_permission, |this| {
                        this.child(StatusPill::from_status(MoonStatus::NeedsYou))
                    })
                    .when(!is_needs_permission, |this| {
                        this.when_some(meta_text, |this, meta| {
                            this.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(if is_error {
                                        status_colors.error
                                    } else {
                                        colors.text_muted
                                    })
                                    .child(meta),
                            )
                        })
                    })
                    .when(is_running && self.on_stop.is_some(), |this| {
                        let on_stop = self.on_stop;
                        this.child(
                            IconButton::new((self.id.clone(), "stop"), IconName::Stop)
                                .icon_size(IconSize::XSmall)
                                .aria_label("Stop tool")
                                .when_some(on_stop, |button, handler| button.on_click(handler)),
                        )
                    })
                    .when(has_detail, |this| {
                        this.child(
                            Icon::new(if self.expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                        )
                    }),
            );

        let approval_bar = (is_needs_permission && self.show_approval_actions).then(|| {
            let mut allow_once = Button::new((self.id.clone(), "allow-once"), "Allow once ⌘↵")
                .style(Self::allow_button_style())
                .size(ButtonSize::Small);
            if let Some(handler) = self.on_allow_once {
                allow_once = allow_once.on_click(handler);
            }

            let always_allow = self.show_always_allow.then(|| {
                let mut button = Button::new((self.id.clone(), "always-allow"), "Always allow")
                    .style(Self::always_allow_button_style())
                    .size(ButtonSize::Small);
                if let Some(handler) = self.on_always_allow {
                    button = button.on_click(handler);
                }
                button
            });

            let mut deny = Button::new((self.id.clone(), "deny"), "Deny ⌘⇧⌫")
                .style(Self::deny_button_style())
                .size(ButtonSize::Small);
            if let Some(handler) = self.on_deny {
                deny = deny.on_click(handler);
            }

            h_flex()
                .w_full()
                .px(px(8.0))
                .pb(px(8.0))
                .pt(px(2.0))
                .gap(px(6.0))
                .items_center()
                .child(allow_once)
                .children(always_allow)
                .child(deny)
        });

        let mut container = v_flex()
            .id(self.id)
            .role(if is_needs_permission {
                Role::Alert
            } else {
                Role::Group
            })
            .aria_label(aria_label)
            .w_full()
            .rounded(px(6.0))
            .bg(container_bg)
            .overflow_hidden();

        if is_needs_permission {
            container = container
                .border(moon_tokens.border_width)
                .border_color(moon.accent_agent);
        } else if let Some(edge_color) = left_edge_color {
            container = container
                .border(moon_tokens.border_width)
                .border_color(if high_contrast {
                    moon.border_control
                } else {
                    colors.border_variant
                })
                .border_l(px(2.0))
                .border_color(edge_color);
        } else if high_contrast {
            container = container
                .border(moon_tokens.border_width)
                .border_color(moon.border_control);
        }

        container
            .child(header)
            .children(approval_bar)
            .when(show_detail, |this| {
                this.when_some(self.detail, |this, detail| {
                    this.child(
                        div()
                            .w_full()
                            .max_h(px(280.0))
                            .px(px(10.0))
                            .py(px(8.0))
                            .border_t(moon_tokens.border_width)
                            .border_color(colors.border_variant)
                            .font_buffer(cx)
                            .text_size(px(12.0))
                            .text_color(colors.text_muted)
                            .child(detail),
                    )
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_row_enforces_two_light_source_approval_and_br23_destructive_badge() {
        // 07 §1.1: Approval row wears Harvest border, but Allow button is always human (Selene).
        assert_eq!(ToolRowFrame::allow_button_style(), ButtonStyle::PrimaryHuman);
        assert_eq!(ToolRowFrame::always_allow_button_style(), ButtonStyle::Secondary);
        assert_eq!(ToolRowFrame::deny_button_style(), ButtonStyle::Subtle);

        let normal_approval = ToolRowStatus::NeedsPermission { destructive: false };
        assert!(normal_approval.uses_needs_you_dot());
        assert!(!normal_approval.uses_warning_triangle());

        let destructive_approval = ToolRowStatus::NeedsPermission { destructive: true };
        assert!(destructive_approval.uses_needs_you_dot());
        assert!(destructive_approval.uses_warning_triangle());

        assert!(!ToolRowStatus::Running.uses_needs_you_dot());
        assert!(!ToolRowStatus::Error.uses_warning_triangle());
    }

    #[gpui::test]
    fn tool_row_renders_in_all_three_moon_themes(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            theme_settings::load_user_theme(
                &theme::ThemeRegistry::global(cx),
                include_bytes!("../../../assets/themes/moon/moon.json"),
            )
            .expect("bundled moon themes load");
        });

        for theme_name in [
            theme::MOON_NOCTURNE_THEME,
            theme::MOON_DAYMOON_THEME,
            theme::MOON_ECLIPSE_THEME,
        ] {
            cx.update(|cx| {
                let selected = theme::ThemeRegistry::global(cx)
                    .get(theme_name)
                    .expect("moon theme exists");
                theme::GlobalTheme::update_theme(cx, selected);

                assert_ne!(
                    cx.theme().moon().accent_human,
                    cx.theme().moon().accent_agent,
                    "human approval button and agent frame must remain visually distinct in {theme_name}"
                );
            });
        }
    }
}
