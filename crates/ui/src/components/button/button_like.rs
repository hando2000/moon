use std::time::Instant;

use documented::Documented;
use gpui::{
    AnyElement, AnyView, BoxShadow, ClickEvent, CursorStyle, DefiniteLength, FocusHandle, Hsla,
    MouseButton, MouseClickEvent, MouseDownEvent, MouseUpEvent, Rems, Role, StyleRefinement,
    Toggled, point, relative, transparent_black,
};
use smallvec::SmallVec;

use crate::{DynamicSpacing, ElevationIndex, prelude::*};

/// A trait for buttons that can be Selected. Enables setting the [`ButtonStyle`] of a button when it is selected.
pub trait SelectableButton: Toggleable {
    fn selected_style(self, style: ButtonStyle) -> Self;
}

/// A common set of traits all buttons must implement.
pub trait ButtonCommon: Clickable + Disableable {
    /// A unique element ID to identify the button.
    fn id(&self) -> &ElementId;

    /// The visual style of the button.
    ///
    /// Most commonly will be [`ButtonStyle::Subtle`], or [`ButtonStyle::Filled`]
    /// for an emphasized button.
    fn style(self, style: ButtonStyle) -> Self;

    /// The size of the button.
    ///
    /// Most buttons will use the default size.
    ///
    /// [`ButtonSize`] can also be used to help build non-button elements
    /// that are consistently sized with buttons.
    fn size(self, size: ButtonSize) -> Self;

    /// The tooltip that shows when a user hovers over the button.
    ///
    /// Nearly all interactable elements should have a tooltip. Some example
    /// exceptions might a scroll bar, or a slider.
    fn tooltip(self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self;

    fn tab_index(self, tab_index: impl Into<isize>) -> Self;

    fn layer(self, elevation: ElevationIndex) -> Self;

    fn track_focus(self, focus_handle: &FocusHandle) -> Self;
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum IconPosition {
    #[default]
    Start,
    End,
}

#[derive(Default, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
pub enum KeybindingPosition {
    Start,
    #[default]
    End,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum TintColor {
    #[default]
    Accent,
    Error,
    Warning,
    Success,
}

impl TintColor {
    fn button_like_style(self, cx: &mut App) -> ButtonLikeStyles {
        match self {
            TintColor::Accent => ButtonLikeStyles {
                background: cx.theme().status().info_background,
                border_color: cx.theme().status().info_border,
                label_color: cx.theme().colors().text,
                icon_color: cx.theme().colors().text,
            },
            TintColor::Error => ButtonLikeStyles {
                background: cx.theme().status().error_background,
                border_color: cx.theme().status().error_border,
                label_color: cx.theme().colors().text,
                icon_color: cx.theme().colors().text,
            },
            TintColor::Warning => ButtonLikeStyles {
                background: cx.theme().status().warning_background,
                border_color: cx.theme().status().warning_border,
                label_color: cx.theme().colors().text,
                icon_color: cx.theme().colors().text,
            },
            TintColor::Success => ButtonLikeStyles {
                background: cx.theme().status().success_background,
                border_color: cx.theme().status().success_border,
                label_color: cx.theme().colors().text,
                icon_color: cx.theme().colors().text,
            },
        }
    }
}

impl From<TintColor> for Color {
    fn from(tint: TintColor) -> Self {
        match tint {
            TintColor::Accent => Color::Accent,
            TintColor::Error => Color::Error,
            TintColor::Warning => Color::Warning,
            TintColor::Success => Color::Success,
        }
    }
}

// Used to go from ButtonStyle -> Color through tint colors.
impl From<ButtonStyle> for Color {
    fn from(style: ButtonStyle) -> Self {
        match style {
            ButtonStyle::Tinted(tint) => tint.into(),
            ButtonStyle::Destructive | ButtonStyle::Danger => Color::Error,
            _ => Color::Default,
        }
    }
}

/// The visual appearance of a button.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum ButtonStyle {
    /// A high-emphasis primary action button.
    Primary,

    /// Moon primary action owned by the human light source (Selene).
    ///
    /// Used for human decisions including Allow, Accept, Approve, Save, and Send.
    PrimaryHuman,

    /// Moon primary action delegating new work to an agent (Harvest).
    ///
    /// Used only to start or retry agent work (e.g. "Ask Claude", "Restart session").
    PrimaryAgent,

    /// Moon secondary button on an elevated surface with a control border.
    Secondary,

    /// Moon contextual destructive button with an error wash and border.
    Danger,

    /// Moon solid destructive confirmation button (e.g. inside Eclipse confirm dialogs).
    DangerSolid,

    /// A destructive action button using semantic error styling.
    Destructive,

    /// A filled button with a solid background color. Provides emphasis versus
    /// the more common subtle button.
    Filled,

    /// Used to emphasize a button in some way, like a selected state, or a semantic
    /// coloring like an error or success button.
    Tinted(TintColor),

    /// Usually used as a secondary action that should have more emphasis than
    /// a fully transparent button.
    Outlined,

    /// A more de-emphasized version of the outlined button.
    OutlinedGhost,

    /// Like [`ButtonStyle::Outlined`], but with a caller-provided border color.
    OutlinedCustom(Hsla),

    /// The default button style, used for most buttons. Has a transparent background,
    /// but has a background color to indicate states like hover and active.
    #[default]
    Subtle,

    /// Used for buttons that only change foreground color on hover and active states.
    ///
    /// TODO: Better docs for this.
    Transparent,
}

/// Rounding for a button that may have straight edges.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
pub(crate) struct ButtonLikeRounding {
    /// Top-left corner rounding
    pub top_left: bool,
    /// Top-right corner rounding
    pub top_right: bool,
    /// Bottom-right corner rounding
    pub bottom_right: bool,
    /// Bottom-left corner rounding
    pub bottom_left: bool,
}

impl ButtonLikeRounding {
    pub const ALL: Self = Self {
        top_left: true,
        top_right: true,
        bottom_right: true,
        bottom_left: true,
    };
    pub const LEFT: Self = Self {
        top_left: true,
        top_right: false,
        bottom_right: false,
        bottom_left: true,
    };
    pub const RIGHT: Self = Self {
        top_left: false,
        top_right: true,
        bottom_right: true,
        bottom_left: false,
    };
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ButtonLikeStyles {
    pub background: Hsla,
    #[allow(unused)]
    pub border_color: Hsla,
    #[allow(unused)]
    pub label_color: Hsla,
    #[allow(unused)]
    pub icon_color: Hsla,
}

fn element_bg_from_elevation(elevation: Option<ElevationIndex>, cx: &mut App) -> Hsla {
    match elevation {
        Some(ElevationIndex::Background) => cx.theme().colors().element_background,
        Some(ElevationIndex::ElevatedSurface) => cx.theme().colors().elevated_surface_background,
        Some(ElevationIndex::Surface) => cx.theme().colors().surface_background,
        Some(ElevationIndex::ModalSurface) => cx.theme().colors().background,
        _ => cx.theme().colors().element_background,
    }
}

fn shift_lightness(mut color: Hsla, delta: f32) -> Hsla {
    color.l = (color.l + delta).clamp(0.0, 1.0);
    color
}

impl ButtonStyle {
    /// Returns `true` for the two-light-source Moon button variants defined in 05 A-01.
    pub fn is_moon_variant(self) -> bool {
        matches!(
            self,
            ButtonStyle::PrimaryHuman
                | ButtonStyle::PrimaryAgent
                | ButtonStyle::Secondary
                | ButtonStyle::Danger
                | ButtonStyle::DangerSolid
        )
    }

    pub(crate) fn enabled(
        self,
        elevation: Option<ElevationIndex>,
        cx: &mut App,
    ) -> ButtonLikeStyles {
        match self {
            ButtonStyle::Primary | ButtonStyle::PrimaryHuman => {
                let moon = cx.theme().moon();
                ButtonLikeStyles {
                    background: moon.accent_human,
                    border_color: transparent_black(),
                    label_color: moon.text_on_accent,
                    icon_color: moon.text_on_accent,
                }
            }
            ButtonStyle::PrimaryAgent => {
                let moon = cx.theme().moon();
                ButtonLikeStyles {
                    background: moon.accent_agent,
                    border_color: transparent_black(),
                    label_color: moon.text_on_agent,
                    icon_color: moon.text_on_agent,
                }
            }
            ButtonStyle::Secondary => {
                let theme = cx.theme();
                ButtonLikeStyles {
                    background: theme.moon().surface_elevated,
                    border_color: theme.moon().border_control,
                    label_color: theme.colors().text,
                    icon_color: theme.colors().text,
                }
            }
            ButtonStyle::Danger => {
                let error = cx.theme().status().error;
                ButtonLikeStyles {
                    background: error.opacity(0.14),
                    border_color: error.opacity(0.40),
                    label_color: error,
                    icon_color: error,
                }
            }
            ButtonStyle::DangerSolid => {
                let theme = cx.theme();
                ButtonLikeStyles {
                    background: theme.status().error,
                    border_color: transparent_black(),
                    label_color: theme.moon().text_on_agent,
                    icon_color: theme.moon().text_on_agent,
                }
            }
            ButtonStyle::Destructive => ButtonLikeStyles {
                background: cx.theme().status().error_background,
                border_color: cx.theme().status().error_border,
                label_color: Color::Error.color(cx),
                icon_color: Color::Error.color(cx),
            },
            ButtonStyle::Filled => ButtonLikeStyles {
                background: element_bg_from_elevation(elevation, cx),
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Tinted(tint) => tint.button_like_style(cx),
            ButtonStyle::Outlined => ButtonLikeStyles {
                background: element_bg_from_elevation(elevation, cx),
                border_color: cx.theme().colors().border_variant,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedGhost => ButtonLikeStyles {
                background: transparent_black(),
                border_color: cx.theme().colors().border_variant,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedCustom(border_color) => ButtonLikeStyles {
                background: transparent_black(),
                border_color,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Subtle => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_background,
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Transparent => ButtonLikeStyles {
                background: transparent_black(),
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
        }
    }

    pub(crate) fn hovered(
        self,
        _elevation: Option<ElevationIndex>,
        cx: &mut App,
    ) -> ButtonLikeStyles {
        match self {
            ButtonStyle::Primary | ButtonStyle::PrimaryHuman => {
                let moon = cx.theme().moon();
                ButtonLikeStyles {
                    background: moon.accent_human_hover,
                    border_color: transparent_black(),
                    label_color: moon.text_on_accent,
                    icon_color: moon.text_on_accent,
                }
            }
            ButtonStyle::PrimaryAgent => {
                let moon = cx.theme().moon();
                ButtonLikeStyles {
                    background: moon.accent_agent_hover,
                    border_color: transparent_black(),
                    label_color: moon.text_on_agent,
                    icon_color: moon.text_on_agent,
                }
            }
            ButtonStyle::Secondary => {
                let theme = cx.theme();
                ButtonLikeStyles {
                    background: theme.colors().element_hover,
                    border_color: theme.moon().border_control,
                    label_color: theme.colors().text,
                    icon_color: theme.colors().text,
                }
            }
            ButtonStyle::Danger => {
                let error = cx.theme().status().error;
                ButtonLikeStyles {
                    background: error.opacity(0.20),
                    border_color: error,
                    label_color: error,
                    icon_color: error,
                }
            }
            ButtonStyle::DangerSolid => {
                let theme = cx.theme();
                let delta = if theme.appearance.is_light() {
                    -0.06
                } else {
                    0.06
                };
                ButtonLikeStyles {
                    background: shift_lightness(theme.status().error, delta),
                    border_color: transparent_black(),
                    label_color: theme.moon().text_on_agent,
                    icon_color: theme.moon().text_on_agent,
                }
            }
            ButtonStyle::Destructive => {
                let mut background = cx.theme().status().error_background;
                if background.a < 0.99 {
                    background.a = (background.a + 0.05).min(0.22);
                } else {
                    background = cx.theme().darken(background, 0.05, 0.12);
                }
                ButtonLikeStyles {
                    background,
                    border_color: cx.theme().status().error,
                    label_color: Color::Error.color(cx),
                    icon_color: Color::Error.color(cx),
                }
            }
            ButtonStyle::Filled => ButtonLikeStyles {
                background: cx.theme().colors().element_hover,
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Tinted(tint) => {
                let mut styles = tint.button_like_style(cx);
                let theme = cx.theme();
                styles.background = theme.darken(styles.background, 0.05, 0.2);
                styles
            }
            ButtonStyle::Outlined => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_hover,
                border_color: cx.theme().colors().border,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedGhost => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_hover,
                border_color: cx.theme().colors().border,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedCustom(border_color) => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_hover,
                border_color,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Subtle => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_hover,
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Transparent => ButtonLikeStyles {
                background: transparent_black(),
                border_color: transparent_black(),
                // TODO: These are not great
                label_color: Color::Muted.color(cx),
                // TODO: These are not great
                icon_color: Color::Muted.color(cx),
            },
        }
    }

    pub(crate) fn active(self, cx: &mut App) -> ButtonLikeStyles {
        match self {
            ButtonStyle::Primary | ButtonStyle::PrimaryHuman => {
                let moon = cx.theme().moon();
                ButtonLikeStyles {
                    background: moon.accent_human_pressed,
                    border_color: transparent_black(),
                    label_color: moon.text_on_accent,
                    icon_color: moon.text_on_accent,
                }
            }
            ButtonStyle::PrimaryAgent => {
                let moon = cx.theme().moon();
                ButtonLikeStyles {
                    background: moon.accent_agent_pressed,
                    border_color: transparent_black(),
                    label_color: moon.text_on_agent,
                    icon_color: moon.text_on_agent,
                }
            }
            ButtonStyle::Secondary => {
                let theme = cx.theme();
                ButtonLikeStyles {
                    background: theme.colors().ghost_element_active,
                    border_color: theme.moon().border_control,
                    label_color: theme.colors().text,
                    icon_color: theme.colors().text,
                }
            }
            ButtonStyle::Danger => {
                let error = cx.theme().status().error;
                ButtonLikeStyles {
                    background: error.opacity(0.28),
                    border_color: error,
                    label_color: error,
                    icon_color: error,
                }
            }
            ButtonStyle::DangerSolid => {
                let theme = cx.theme();
                ButtonLikeStyles {
                    background: shift_lightness(theme.status().error, -0.08),
                    border_color: transparent_black(),
                    label_color: theme.moon().text_on_agent,
                    icon_color: theme.moon().text_on_agent,
                }
            }
            ButtonStyle::Destructive => {
                let mut background = cx.theme().status().error_background;
                if background.a < 0.99 {
                    background.a = (background.a + 0.10).min(0.28);
                } else {
                    background = cx.theme().darken(background, 0.10, 0.18);
                }
                ButtonLikeStyles {
                    background,
                    border_color: cx.theme().status().error,
                    label_color: Color::Error.color(cx),
                    icon_color: Color::Error.color(cx),
                }
            }
            ButtonStyle::Filled => ButtonLikeStyles {
                background: cx.theme().colors().element_active,
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Tinted(tint) => tint.button_like_style(cx),
            ButtonStyle::Subtle => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_active,
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Outlined => ButtonLikeStyles {
                background: cx.theme().colors().element_active,
                border_color: cx.theme().colors().border_variant,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedGhost => ButtonLikeStyles {
                background: transparent_black(),
                border_color: cx.theme().colors().border_variant,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedCustom(border_color) => ButtonLikeStyles {
                background: cx.theme().colors().element_active,
                border_color,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Transparent => ButtonLikeStyles {
                background: transparent_black(),
                border_color: transparent_black(),
                // TODO: These are not great
                label_color: Color::Muted.color(cx),
                // TODO: These are not great
                icon_color: Color::Muted.color(cx),
            },
        }
    }

    #[allow(unused)]
    pub(crate) fn disabled(
        self,
        elevation: Option<ElevationIndex>,
        window: &mut Window,
        cx: &mut App,
    ) -> ButtonLikeStyles {
        match self {
            ButtonStyle::PrimaryHuman | ButtonStyle::PrimaryAgent => ButtonLikeStyles {
                background: cx.theme().moon().surface_elevated,
                border_color: transparent_black(),
                label_color: Color::Disabled.color(cx),
                icon_color: Color::Disabled.color(cx),
            },
            ButtonStyle::Primary
            | ButtonStyle::Secondary
            | ButtonStyle::Danger
            | ButtonStyle::DangerSolid
            | ButtonStyle::Destructive => ButtonLikeStyles {
                background: cx.theme().colors().element_disabled,
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Disabled.color(cx),
                icon_color: Color::Disabled.color(cx),
            },
            ButtonStyle::Filled => ButtonLikeStyles {
                background: cx.theme().colors().element_disabled,
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Disabled.color(cx),
                icon_color: Color::Disabled.color(cx),
            },
            ButtonStyle::Tinted(tint) => tint.button_like_style(cx),
            ButtonStyle::Subtle => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_disabled,
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Disabled.color(cx),
                icon_color: Color::Disabled.color(cx),
            },
            ButtonStyle::Outlined => ButtonLikeStyles {
                background: cx.theme().colors().element_disabled,
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedGhost => ButtonLikeStyles {
                background: transparent_black(),
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedCustom(_) => ButtonLikeStyles {
                background: cx.theme().colors().element_disabled,
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Transparent => ButtonLikeStyles {
                background: transparent_black(),
                border_color: transparent_black(),
                label_color: Color::Disabled.color(cx),
                icon_color: Color::Disabled.color(cx),
            },
        }
    }
}

/// The height of a button.
///
/// Can also be used to size non-button elements to align with [`Button`]s.
#[derive(Default, PartialEq, Clone, Copy)]
pub enum ButtonSize {
    /// 40px (onboarding / splash hero CTA).
    XLarge,
    Large,
    /// 28px. Same height as [`ButtonSize::Default`]; kept so existing Medium call sites stay valid.
    Medium,
    /// 24px toolbar `sm`. Compact stays the denser 18px row size.
    Small,
    /// 28px Moon control height (`control.md`).
    #[default]
    Default,
    Compact,
    None,
}

impl ButtonSize {
    pub fn rems(self) -> Rems {
        match self {
            ButtonSize::XLarge => rems_from_px(40_f32),
            ButtonSize::Large => rems_from_px(32_f32),
            ButtonSize::Medium => rems_from_px(28_f32),
            ButtonSize::Small => rems_from_px(24_f32),
            ButtonSize::Default => rems_from_px(28_f32),
            ButtonSize::Compact => rems_from_px(18_f32),
            ButtonSize::None => rems_from_px(16_f32),
        }
    }
}

/// A button-like element that can be used to create a custom button when
/// prebuilt buttons are not sufficient. Use this sparingly, as it is
/// unconstrained and may make the UI feel less consistent.
///
/// This is also used to build the prebuilt buttons.
#[derive(IntoElement, Documented, RegisterComponent)]
pub struct ButtonLike {
    pub(super) base: Div,
    id: ElementId,
    pub(super) style: ButtonStyle,
    pub(super) disabled: bool,
    pub(super) selected: bool,
    pub(super) selected_style: Option<ButtonStyle>,
    pub(super) width: Option<DefiniteLength>,
    pub(super) height: Option<DefiniteLength>,
    pub(super) layer: Option<ElevationIndex>,
    tab_index: Option<isize>,
    size: ButtonSize,
    rounding: Option<ButtonLikeRounding>,
    pub(super) aria_label: Option<SharedString>,
    aria_description: Option<SharedString>,
    pub(super) aria_value: Option<SharedString>,
    pub(super) aria_keyshortcuts: Option<SharedString>,
    pub(super) aria_role: Option<Role>,
    aria_expanded: Option<bool>,
    toggled: Option<bool>,
    tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView>>,
    hoverable_tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView>>,
    cursor_style: CursorStyle,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_right_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    a11y_actions: Vec<(
        gpui::accesskit::Action,
        Box<dyn FnMut(Option<&gpui::accesskit::ActionData>, &mut Window, &mut App) + 'static>,
    )>,
    children: SmallVec<[AnyElement; 2]>,
    focus_handle: Option<FocusHandle>,
}

impl ButtonLike {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            base: div(),
            id: id.into(),
            style: ButtonStyle::default(),
            disabled: false,
            selected: false,
            selected_style: None,
            width: None,
            height: None,
            size: ButtonSize::Default,
            rounding: Some(ButtonLikeRounding::ALL),
            aria_label: None,
            aria_description: None,
            aria_value: None,
            aria_keyshortcuts: None,
            aria_role: None,
            aria_expanded: None,
            toggled: None,
            tooltip: None,
            hoverable_tooltip: None,
            children: SmallVec::new(),
            cursor_style: CursorStyle::PointingHand,
            on_click: None,
            on_right_click: None,
            a11y_actions: Vec::new(),
            layer: None,
            tab_index: None,
            focus_handle: None,
        }
    }

    pub fn new_rounded_left(id: impl Into<ElementId>) -> Self {
        Self::new(id).rounding(ButtonLikeRounding::LEFT)
    }

    pub fn new_rounded_right(id: impl Into<ElementId>) -> Self {
        Self::new(id).rounding(ButtonLikeRounding::RIGHT)
    }

    pub fn new_rounded_all(id: impl Into<ElementId>) -> Self {
        Self::new(id).rounding(ButtonLikeRounding::ALL)
    }

    pub fn opacity(mut self, opacity: f32) -> Self {
        self.base = self.base.opacity(opacity);
        self
    }

    pub fn height(mut self, height: DefiniteLength) -> Self {
        self.height = Some(height);
        self
    }

    pub(crate) fn rounding(mut self, rounding: impl Into<Option<ButtonLikeRounding>>) -> Self {
        self.rounding = rounding.into();
        self
    }

    pub fn on_right_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_right_click = Some(Box::new(handler));
        self
    }

    pub fn hoverable_tooltip(
        mut self,
        tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        self.hoverable_tooltip = Some(Box::new(tooltip));
        self
    }

    /// Sets the label announced by assistive technology for this button.
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// Sets the keyboard shortcut announced by assistive technology for this
    /// button. Use a human-friendly display string (the accelerator shown to
    /// sighted users), e.g. `"Ctrl-S"` - see
    /// [`KeyBinding::keyboard_shortcut_text`](crate::KeyBinding::keyboard_shortcut_text).
    /// [`Button`](crate::Button) sets this automatically from its displayed
    /// keybinding.
    pub fn aria_keyshortcuts(mut self, keyshortcuts: impl Into<SharedString>) -> Self {
        self.aria_keyshortcuts = Some(keyshortcuts.into());
        self
    }

    /// Sets the supplementary description announced by assistive technology
    /// after the button's name, role, and value.
    pub fn aria_description(mut self, description: impl Into<SharedString>) -> Self {
        self.aria_description = Some(description.into());
        self
    }

    /// Sets the current value reported to assistive technology. Use this when
    /// the button represents a control with a value, such as a combobox
    /// trigger whose value is the current selection.
    pub fn aria_value(mut self, value: impl Into<SharedString>) -> Self {
        self.aria_value = Some(value.into());
        self
    }

    /// Overrides the role reported to assistive technology.
    /// Defaults to [`Role::Button`].
    pub fn aria_role(mut self, role: Role) -> Self {
        self.aria_role = Some(role);
        self
    }

    /// Sets the expanded state reported to assistive technology, for buttons
    /// that control a popup (e.g. dropdown or disclosure triggers).
    pub fn aria_expanded(mut self, expanded: bool) -> Self {
        self.aria_expanded = Some(expanded);
        self
    }

    /// Registers a handler for an accessibility action (e.g.
    /// [`accesskit::Action::Expand`]) dispatched by assistive technology to
    /// this button. Also advertises the action to assistive technology.
    pub fn on_a11y_action(
        mut self,
        action: gpui::accesskit::Action,
        listener: impl FnMut(Option<&gpui::accesskit::ActionData>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.a11y_actions.push((action, Box::new(listener)));
        self
    }
}

impl Disableable for ButtonLike {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Toggleable for ButtonLike {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self.toggled = Some(selected);
        self
    }
}

impl SelectableButton for ButtonLike {
    fn selected_style(mut self, style: ButtonStyle) -> Self {
        self.selected_style = Some(style);
        self
    }
}

impl Clickable for ButtonLike {
    fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    fn cursor_style(mut self, cursor_style: CursorStyle) -> Self {
        self.cursor_style = cursor_style;
        self
    }
}

impl FixedWidth for ButtonLike {
    fn width(mut self, width: impl Into<DefiniteLength>) -> Self {
        self.width = Some(width.into());
        self
    }

    fn full_width(mut self) -> Self {
        self.width = Some(relative(1.));
        self
    }
}

impl ButtonCommon for ButtonLike {
    fn id(&self) -> &ElementId {
        &self.id
    }

    fn style(mut self, style: ButtonStyle) -> Self {
        self.style = style;
        self
    }

    fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    fn tooltip(mut self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(tooltip));
        self
    }

    fn tab_index(mut self, tab_index: impl Into<isize>) -> Self {
        self.tab_index = Some(tab_index.into());
        self
    }

    fn layer(mut self, elevation: ElevationIndex) -> Self {
        self.layer = Some(elevation);
        self
    }

    fn track_focus(mut self, focus_handle: &gpui::FocusHandle) -> Self {
        self.focus_handle = Some(focus_handle.clone());
        self
    }
}

impl VisibleOnHover for ButtonLike {
    fn visible_on_hover(mut self, group_name: impl Into<SharedString>) -> Self {
        self.base = self.base.visible_on_hover(group_name);
        self
    }
}

impl ParentElement for ButtonLike {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

#[derive(Default)]
struct ButtonMotion {
    hovered: bool,
    pressed: bool,
    hover_started: Option<Instant>,
    press_started: Option<Instant>,
}

impl ButtonMotion {
    fn amount(on: bool, started: Option<Instant>, duration: std::time::Duration) -> f32 {
        let Some(started) = started else {
            return if on { 1.0 } else { 0.0 };
        };
        let t = crate::moon_ease_progress(started.elapsed(), duration);
        if on { t } else { 1.0 - t }
    }
}

impl RenderOnce for ButtonLike {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let style = self
            .selected_style
            .filter(|_| self.selected)
            .unwrap_or(self.style);

        let is_moon_style = style.is_moon_variant();
        let high_contrast = cx.theme().moon_tokens().high_contrast;
        let moon_border_width = cx.theme().moon_tokens().border_width;
        let has_border = matches!(
            style,
            ButtonStyle::Outlined
                | ButtonStyle::OutlinedGhost
                | ButtonStyle::OutlinedCustom(_)
                | ButtonStyle::Tinted(_)
                | ButtonStyle::Destructive
                | ButtonStyle::Secondary
                | ButtonStyle::Danger
        );
        let enabled_styles = if self.disabled {
            style.disabled(self.layer, window, cx)
        } else {
            style.enabled(self.layer, cx)
        };
        let rim_shadow = (!self.disabled && !high_contrast).then(|| match style {
            ButtonStyle::PrimaryHuman => Some(vec![BoxShadow {
                color: gpui::rgba(0xffffff59).into(),
                offset: point(px(0.), px(1.)),
                blur_radius: px(0.),
                spread_radius: px(0.),
                inset: true,
            }]),
            ButtonStyle::PrimaryAgent => Some(vec![BoxShadow {
                color: gpui::rgba(0xfff0d266).into(),
                offset: point(px(0.), px(1.)),
                blur_radius: px(0.),
                spread_radius: px(0.),
                inset: true,
            }]),
            ButtonStyle::Secondary => Some(vec![BoxShadow {
                color: cx.theme().moon().rim_light_start,
                offset: point(px(0.), px(1.)),
                blur_radius: px(0.),
                spread_radius: px(0.),
                inset: true,
            }]),
            _ => None,
        });

        let motion_duration = crate::hover_press_duration(cx.reduce_motion());
        let motion = window.use_keyed_state(self.id.clone(), cx, |_, _| ButtonMotion::default());
        let motion_state = motion.read(cx);
        let hover_amount = ButtonMotion::amount(
            motion_state.hovered,
            motion_state.hover_started,
            motion_duration,
        );
        let press_amount = ButtonMotion::amount(
            motion_state.pressed,
            motion_state.press_started,
            motion_duration,
        );
        let motion_playing = motion_state
            .hover_started
            .is_some_and(|started| started.elapsed() < motion_duration)
            || motion_state
                .press_started
                .is_some_and(|started| started.elapsed() < motion_duration);
        if motion_playing {
            window.request_animation_frame();
        }
        let hovered_style = style.hovered(self.layer, cx);
        let active_style = style.active(cx);
        let mut background = enabled_styles.background;
        let mut border = enabled_styles.border_color;
        if is_moon_style && !self.disabled {
            background = crate::lerp_hsla(background, hovered_style.background, hover_amount);
            background = crate::lerp_hsla(background, active_style.background, press_amount);
            border = crate::lerp_hsla(border, hovered_style.border_color, hover_amount);
            border = crate::lerp_hsla(border, active_style.border_color, press_amount);
        }

        self.base
            .h_flex()
            .id(self.id.clone())
            .role(self.aria_role.unwrap_or(Role::Button))
            .when_some(self.aria_label, |this, label| this.aria_label(label))
            .when_some(self.aria_keyshortcuts, |this, keyshortcuts| {
                this.aria_keyshortcuts(keyshortcuts)
            })
            .when_some(self.aria_description, |this, description| {
                this.aria_description(description)
            })
            .when_some(self.aria_value, |this, value| this.aria_value(value))
            .when_some(self.aria_expanded, |this, expanded| {
                this.aria_expanded(expanded)
            })
            .when_some(self.toggled, |this, toggled| {
                this.aria_toggled(if toggled {
                    Toggled::True
                } else {
                    Toggled::False
                })
            })
            .when_some(self.tab_index, |this, tab_index| this.tab_index(tab_index))
            .when_some(self.focus_handle, |this, focus_handle| {
                this.track_focus(&focus_handle)
            })
            .font_ui(cx)
            .group("")
            .flex_none()
            .h(self.height.unwrap_or(self.size.rems().into()))
            .when_some(self.width, |this, width| {
                this.w(width).justify_center().text_center()
            })
            .when(has_border, |this| {
                if is_moon_style {
                    this.border(moon_border_width)
                } else {
                    this.border_1()
                }
            })
            .when_some(self.rounding, |this, rounding| {
                if is_moon_style {
                    let radius = if self.size == ButtonSize::XLarge {
                        px(10.0)
                    } else {
                        px(6.0)
                    };
                    this.when(rounding.top_left, |this| this.rounded_tl(radius))
                        .when(rounding.top_right, |this| this.rounded_tr(radius))
                        .when(rounding.bottom_right, |this| this.rounded_br(radius))
                        .when(rounding.bottom_left, |this| this.rounded_bl(radius))
                } else {
                    this.when(rounding.top_left, |this| this.rounded_tl_sm())
                        .when(rounding.top_right, |this| this.rounded_tr_sm())
                        .when(rounding.bottom_right, |this| this.rounded_br_sm())
                        .when(rounding.bottom_left, |this| this.rounded_bl_sm())
                }
            })
            .gap(DynamicSpacing::Base04.rems(cx))
            .map(|this| match self.size {
                ButtonSize::XLarge => this.px(px(20.0)),
                ButtonSize::Large if is_moon_style => this.px(px(16.0)),
                ButtonSize::Medium if is_moon_style => this.px(px(12.0)),
                ButtonSize::Small => this.px(px(8.0)),
                ButtonSize::Large | ButtonSize::Medium => this.px(DynamicSpacing::Base08.rems(cx)),
                ButtonSize::Default | ButtonSize::Compact => {
                    this.px(DynamicSpacing::Base04.rems(cx))
                }
                ButtonSize::None => this.px_px(),
            })
            .border_color(border)
            .bg(background)
            .when_some(rim_shadow.flatten(), |this, shadows| this.shadow(shadows))
            .when(self.disabled, |this| {
                if self.cursor_style == CursorStyle::PointingHand {
                    this.cursor_not_allowed()
                } else {
                    this.cursor(self.cursor_style)
                }
            })
            .when(!self.disabled, |this| {
                let hovered_style = style.hovered(self.layer, cx);
                let active_style = style.active(cx);
                let focus_ring_color = if style == ButtonStyle::PrimaryAgent {
                    cx.theme().moon().accent_agent
                } else {
                    cx.theme().colors().border_focused
                };
                let mut focus_shadows = vec![BoxShadow {
                    color: focus_ring_color,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(2.),
                    inset: false,
                }];
                let glow_blur = cx.theme().moon_tokens().focus_glow_blur;
                if is_moon_style && !high_contrast && glow_blur > px(0.0) {
                    let glow_color = if style == ButtonStyle::PrimaryAgent {
                        cx.theme().moon().accent_agent_glow
                    } else {
                        cx.theme().moon().focus_glow
                    };
                    focus_shadows.push(BoxShadow {
                        color: glow_color,
                        offset: point(px(0.), px(0.)),
                        blur_radius: glow_blur,
                        spread_radius: px(0.),
                        inset: false,
                    });
                }

                let motion_for_hover = motion.clone();
                // Hover and press handlers run outside layout, prepaint, and paint.
                // `Window::request_animation_frame` needs the current view, which only
                // exists in those phases. Notifying the motion entity redraws the button;
                // while the transition is still playing, render requests the next frame.
                this.cursor(self.cursor_style)
                    .on_hover(move |hovered, _, cx| {
                        motion_for_hover.update(cx, |state, cx| {
                            if state.hovered == *hovered {
                                return;
                            }
                            state.hovered = *hovered;
                            state.hover_started = Some(Instant::now());
                            cx.notify();
                        });
                    })
                    .on_mouse_down(MouseButton::Left, {
                        let motion = motion.clone();
                        move |_, _, cx| {
                            motion.update(cx, |state, cx| {
                                state.pressed = true;
                                state.press_started = Some(Instant::now());
                                cx.notify();
                            });
                        }
                    })
                    .on_mouse_up(MouseButton::Left, {
                        let motion = motion.clone();
                        move |_, _, cx| {
                            motion.update(cx, |state, cx| {
                                state.pressed = false;
                                state.press_started = Some(Instant::now());
                                cx.notify();
                            });
                        }
                    })
                    .when(!is_moon_style, |this| {
                        this.hover(move |refinement: StyleRefinement| {
                            let refinement = refinement.bg(hovered_style.background);
                            if has_border {
                                refinement.border_color(hovered_style.border_color)
                            } else {
                                refinement
                            }
                        })
                        .active(move |active: StyleRefinement| {
                            let active = active.bg(active_style.background);
                            if has_border {
                                active.border_color(active_style.border_color)
                            } else {
                                active
                            }
                        })
                    })
                    .focus_visible(move |refinement: StyleRefinement| {
                        refinement.shadow(focus_shadows)
                    })
            })
            .when_some(
                self.on_right_click.filter(|_| !self.disabled),
                |this, on_right_click| {
                    this.on_mouse_down(MouseButton::Right, |_event, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_mouse_up(
                        MouseButton::Right,
                        move |event, window, cx| {
                            cx.stop_propagation();
                            let click_event = ClickEvent::Mouse(MouseClickEvent {
                                down: MouseDownEvent {
                                    button: MouseButton::Right,
                                    position: event.position,
                                    modifiers: event.modifiers,
                                    click_count: 1,
                                    first_mouse: false,
                                },
                                up: MouseUpEvent {
                                    button: MouseButton::Right,
                                    position: event.position,
                                    modifiers: event.modifiers,
                                    click_count: 1,
                                },
                            });
                            (on_right_click)(&click_event, window, cx)
                        },
                    )
                },
            )
            .when_some(
                self.on_click.filter(|_| !self.disabled),
                |this, on_click| {
                    this.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            (on_click)(event, window, cx)
                        })
                },
            )
            .when_some(self.tooltip, |this, tooltip| {
                this.tooltip(move |window, cx| tooltip(window, cx))
            })
            .when_some(self.hoverable_tooltip, |this, tooltip| {
                this.hoverable_tooltip(move |window, cx| tooltip(window, cx))
            })
            .map(|mut this| {
                for (action, listener) in self.a11y_actions {
                    this = this.on_a11y_action(action, listener);
                }
                this
            })
            .children(self.children)
    }
}

impl Component for ButtonLike {
    fn scope() -> ComponentScope {
        ComponentScope::Input
    }

    fn sort_name() -> &'static str {
        // ButtonLike should be at the bottom of the button list
        "ButtonZ"
    }

    fn description() -> &'static str {
        ButtonLike::DOCS
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .children(vec![
                example_group(vec![
                    single_example(
                        "Default",
                        ButtonLike::new("default")
                            .child(Label::new("Default"))
                            .into_any_element(),
                    ),
                    single_example(
                        "Filled",
                        ButtonLike::new("filled")
                            .style(ButtonStyle::Filled)
                            .child(Label::new("Filled"))
                            .into_any_element(),
                    ),
                    single_example(
                        "Subtle",
                        ButtonLike::new("outline")
                            .style(ButtonStyle::Subtle)
                            .child(Label::new("Subtle"))
                            .into_any_element(),
                    ),
                    single_example(
                        "Tinted",
                        ButtonLike::new("tinted_accent_style")
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .child(Label::new("Accent"))
                            .into_any_element(),
                    ),
                    single_example(
                        "Transparent",
                        ButtonLike::new("transparent")
                            .style(ButtonStyle::Transparent)
                            .child(Label::new("Transparent"))
                            .into_any_element(),
                    ),
                ]),
                example_group_with_title(
                    "Button Group Constructors",
                    vec![
                        single_example(
                            "Left Rounded",
                            ButtonLike::new_rounded_left("left_rounded")
                                .child(Label::new("Left Rounded"))
                                .style(ButtonStyle::Filled)
                                .into_any_element(),
                        ),
                        single_example(
                            "Right Rounded",
                            ButtonLike::new_rounded_right("right_rounded")
                                .child(Label::new("Right Rounded"))
                                .style(ButtonStyle::Filled)
                                .into_any_element(),
                        ),
                        single_example(
                            "Button Group",
                            h_flex()
                                .gap_px()
                                .child(
                                    ButtonLike::new_rounded_left("bg_left")
                                        .child(Label::new("Left"))
                                        .style(ButtonStyle::Filled),
                                )
                                .child(
                                    ButtonLike::new_rounded_right("bg_right")
                                        .child(Label::new("Right"))
                                        .style(ButtonStyle::Filled),
                                )
                                .into_any_element(),
                        ),
                    ],
                ),
            ])
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_size_covers_canonical_moon_heights() {
        assert_eq!(ButtonSize::Small.rems(), rems_from_px(24.0_f32));
        assert_eq!(ButtonSize::Compact.rems(), rems_from_px(18.0_f32));
        assert_eq!(ButtonSize::Default.rems(), rems_from_px(28.0_f32));
        assert_eq!(ButtonSize::Medium.rems(), ButtonSize::Default.rems());
        assert_eq!(ButtonSize::Large.rems(), rems_from_px(32.0_f32));
        assert_eq!(ButtonSize::XLarge.rems(), rems_from_px(40.0_f32));
    }

    #[gpui::test]
    fn two_light_source_button_styles_use_canonical_tokens_in_three_themes(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            theme_settings::load_user_theme(
                &theme::ThemeRegistry::global(cx),
                include_bytes!("../../../../../assets/themes/moon/moon.json"),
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

                let human = ButtonStyle::PrimaryHuman.enabled(None, cx);
                let agent = ButtonStyle::PrimaryAgent.enabled(None, cx);
                let danger = ButtonStyle::Danger.enabled(None, cx);
                let danger_solid = ButtonStyle::DangerSolid.enabled(None, cx);
                let secondary = ButtonStyle::Secondary.enabled(None, cx);

                assert_eq!(human.background, cx.theme().moon().accent_human);
                assert_eq!(human.label_color, cx.theme().moon().text_on_accent);
                assert_eq!(agent.background, cx.theme().moon().accent_agent);
                assert_eq!(agent.label_color, cx.theme().moon().text_on_agent);
                assert_ne!(
                    human.background, agent.background,
                    "human (Selene) and agent (Harvest) buttons must be distinct in {theme_name}"
                );
                assert_eq!(danger.label_color, cx.theme().status().error);
                assert_eq!(danger_solid.background, cx.theme().status().error);
                assert_eq!(danger_solid.label_color, cx.theme().moon().text_on_agent);
                assert_eq!(secondary.background, cx.theme().moon().surface_elevated);
                assert_eq!(secondary.border_color, cx.theme().moon().border_control);
            });
        }
    }

    #[gpui::test]
    fn hover_and_press_do_not_request_frames_outside_paint(cx: &mut gpui::TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;

        use gpui::{Modifiers, Render, point};

        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });

        struct HoverableButtons {
            clicks: Rc<Cell<usize>>,
        }

        impl Render for HoverableButtons {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let moon_clicks = self.clicks.clone();
                let plain_clicks = self.clicks.clone();
                v_flex()
                    .size_full()
                    .child(
                        Button::new("moon", "Hover")
                            .style(ButtonStyle::Secondary)
                            .full_width()
                            .on_click(move |_, _, _| moon_clicks.set(moon_clicks.get() + 1)),
                    )
                    .child(
                        Button::new("plain", "Plain")
                            .full_width()
                            .on_click(move |_, _, _| plain_clicks.set(plain_clicks.get() + 1)),
                    )
            }
        }

        let clicks = Rc::new(Cell::new(0));
        let (_view, cx) = cx.add_window_view({
            let clicks = clicks.clone();
            move |_, _| HoverableButtons { clicks }
        });

        // Default controls are 28px tall and stack from the top of the root.
        let on_moon = point(px(12.), px(8.));
        let on_plain = point(px(12.), px(36.));
        let away = point(px(8.), px(400.));
        let modifiers = Modifiers::default();

        cx.simulate_mouse_move(on_moon, None, modifiers);
        cx.simulate_click(on_moon, modifiers);
        cx.simulate_mouse_move(on_plain, None, modifiers);
        cx.simulate_click(on_plain, modifiers);
        cx.simulate_mouse_move(away, None, modifiers);

        assert_eq!(
            clicks.get(),
            2,
            "both buttons should receive the pointer so hover and press handlers run"
        );

        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }

    #[gpui::test]
    fn sweeping_across_one_hundred_buttons_does_not_panic(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, Render, point};

        const BUTTON_COUNT: usize = 100;
        const ROW_HEIGHT: f32 = 28.;

        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });

        struct ManyButtons;

        impl Render for ManyButtons {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                v_flex()
                    .size_full()
                    .children((0..BUTTON_COUNT).map(|index| {
                        Button::new(("sweep", index), "Hover")
                            .style(if index % 2 == 0 {
                                ButtonStyle::Secondary
                            } else {
                                ButtonStyle::Subtle
                            })
                            .full_width()
                    }))
            }
        }

        let (_view, cx) = cx.add_window_view(|_, _| ManyButtons);
        cx.simulate_resize(gpui::size(px(320.), px(ROW_HEIGHT * BUTTON_COUNT as f32)));
        let modifiers = Modifiers::default();

        for _ in 0..2 {
            for index in 0..BUTTON_COUNT {
                let position = point(px(12.), px(ROW_HEIGHT * index as f32 + ROW_HEIGHT / 2.));
                cx.simulate_mouse_move(position, None, modifiers);
            }
            for index in (0..BUTTON_COUNT).rev() {
                let position = point(px(12.), px(ROW_HEIGHT * index as f32 + ROW_HEIGHT / 2.));
                cx.simulate_mouse_move(position, None, modifiers);
            }
        }

        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}
