use crate::{IconButtonShape, prelude::*};

use gpui::{prelude::FluentBuilder, *};
use smallvec::SmallVec;
use theme::ActiveTheme;

#[derive(IntoElement)]
pub struct Modal {
    id: ElementId,
    header: ModalHeader,
    children: SmallVec<[AnyElement; 2]>,
    footer: Option<ModalFooter>,
    container_id: ElementId,
    container_scroll_handler: Option<ScrollHandle>,
}

impl Modal {
    pub fn new(id: impl Into<SharedString>, scroll_handle: Option<ScrollHandle>) -> Self {
        let id = id.into();

        let container_id = ElementId::Name(format!("{}_container", id).into());
        Self {
            id: ElementId::Name(id),
            header: ModalHeader::new(),
            children: SmallVec::new(),
            footer: None,
            container_id,
            container_scroll_handler: scroll_handle,
        }
    }

    pub fn header(mut self, header: ModalHeader) -> Self {
        self.header = header;
        self
    }

    pub fn section(mut self, section: Section) -> Self {
        self.children.push(section.into_any_element());
        self
    }

    pub fn footer(mut self, footer: ModalFooter) -> Self {
        self.footer = Some(footer);
        self
    }

    pub fn show_dismiss(mut self, show: bool) -> Self {
        self.header.show_dismiss_button = show;
        self
    }

    pub fn show_back(mut self, show: bool) -> Self {
        self.header.show_back_button = show;
        self
    }
}

impl ParentElement for Modal {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for Modal {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        v_flex()
            .id(self.id.clone())
            .size_full()
            .flex_1()
            .overflow_hidden()
            .child(self.header)
            .child(
                v_flex()
                    .id(self.container_id.clone())
                    .w_full()
                    .flex_1()
                    .gap(DynamicSpacing::Base08.rems(cx))
                    .when_some(
                        self.container_scroll_handler,
                        |this, container_scroll_handle| {
                            this.overflow_y_scroll()
                                .track_scroll(&container_scroll_handle)
                        },
                    )
                    .children(self.children),
            )
            .children(self.footer)
    }
}

#[derive(IntoElement)]
pub struct ModalHeader {
    icon: Option<Icon>,
    headline: Option<SharedString>,
    description: Option<SharedString>,
    children: SmallVec<[AnyElement; 2]>,
    show_dismiss_button: bool,
    show_back_button: bool,
}

impl Default for ModalHeader {
    fn default() -> Self {
        Self::new()
    }
}

impl ModalHeader {
    pub fn new() -> Self {
        Self {
            icon: None,
            headline: None,
            description: None,
            children: SmallVec::new(),
            show_dismiss_button: false,
            show_back_button: false,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Set the headline of the modal.
    ///
    /// This will insert the headline as the first item
    /// of `children` if it is not already present.
    pub fn headline(mut self, headline: impl Into<SharedString>) -> Self {
        self.headline = Some(headline.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn show_dismiss_button(mut self, show: bool) -> Self {
        self.show_dismiss_button = show;
        self
    }

    pub fn show_back_button(mut self, show: bool) -> Self {
        self.show_back_button = show;
        self
    }
}

impl ParentElement for ModalHeader {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for ModalHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut children = self.children;

        if let Some(headline) = self.headline {
            children.insert(
                0,
                Headline::new(headline)
                    .size(HeadlineSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            );
        }

        h_flex()
            .min_w_0()
            .flex_none()
            .justify_between()
            .w_full()
            .px(DynamicSpacing::Base12.rems(cx))
            .pt(DynamicSpacing::Base08.rems(cx))
            .pb(DynamicSpacing::Base04.rems(cx))
            .gap(DynamicSpacing::Base08.rems(cx))
            .when(self.show_back_button, |this| {
                this.child(
                    IconButton::new("back", IconName::ArrowLeft)
                        .shape(IconButtonShape::Square)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(menu::Cancel.boxed_clone(), cx);
                        }),
                )
            })
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .justify_between()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .when_some(self.icon, |this, icon| this.child(icon))
                                    .children(children),
                            )
                            .when(self.show_dismiss_button, |this| {
                                this.child(
                                    IconButton::new("dismiss", IconName::Close)
                                        .icon_size(IconSize::Small)
                                        .on_click(|_, window, cx| {
                                            window.dispatch_action(menu::Cancel.boxed_clone(), cx);
                                        }),
                                )
                            }),
                    )
                    .when_some(self.description, |this, description| {
                        this.child(Label::new(description).color(Color::Muted).mb_2().flex_1())
                    }),
            )
    }
}

#[derive(IntoElement)]
pub struct ModalRow {
    children: SmallVec<[AnyElement; 2]>,
}

impl Default for ModalRow {
    fn default() -> Self {
        Self::new()
    }
}

impl ModalRow {
    pub fn new() -> Self {
        Self {
            children: SmallVec::new(),
        }
    }
}

impl ParentElement for ModalRow {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for ModalRow {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        h_flex().w_full().py_1().children(self.children)
    }
}

#[derive(IntoElement)]
pub struct ModalFooter {
    start_slot: Option<AnyElement>,
    end_slot: Option<AnyElement>,
}

impl Default for ModalFooter {
    fn default() -> Self {
        Self::new()
    }
}

impl ModalFooter {
    pub fn new() -> Self {
        Self {
            start_slot: None,
            end_slot: None,
        }
    }

    pub fn start_slot<E: IntoElement>(mut self, start_slot: impl Into<Option<E>>) -> Self {
        self.start_slot = start_slot.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot<E: IntoElement>(mut self, end_slot: impl Into<Option<E>>) -> Self {
        self.end_slot = end_slot.into().map(IntoElement::into_any_element);
        self
    }
}

impl RenderOnce for ModalFooter {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .w_full()
            .p(DynamicSpacing::Base08.rems(cx))
            .flex_none()
            .justify_between()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .child(div().when_some(self.start_slot, |this, start_slot| this.child(start_slot)))
            .child(div().when_some(self.end_slot, |this, end_slot| this.child(end_slot)))
    }
}

#[derive(IntoElement)]
pub struct Section {
    contained: bool,
    padded: bool,
    header: Option<SectionHeader>,
    meta: Option<SharedString>,
    children: SmallVec<[AnyElement; 2]>,
}

impl Default for Section {
    fn default() -> Self {
        Self::new()
    }
}

impl Section {
    pub fn new() -> Self {
        Self {
            contained: false,
            padded: true,
            header: None,
            meta: None,
            children: SmallVec::new(),
        }
    }

    pub fn new_contained() -> Self {
        Self {
            contained: true,
            padded: true,
            header: None,
            meta: None,
            children: SmallVec::new(),
        }
    }

    pub fn contained(mut self, contained: bool) -> Self {
        self.contained = contained;
        self
    }

    pub fn header(mut self, header: SectionHeader) -> Self {
        self.header = Some(header);
        self
    }

    pub fn meta(mut self, meta: impl Into<SharedString>) -> Self {
        self.meta = Some(meta.into());
        self
    }
    pub fn padded(mut self, padded: bool) -> Self {
        self.padded = padded;
        self
    }
}

impl ParentElement for Section {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for Section {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut section_bg = cx.theme().colors().text;
        section_bg.fade_out(0.96);

        let children = if self.contained {
            v_flex()
                .flex_1()
                .when(self.padded, |this| this.px(DynamicSpacing::Base12.rems(cx)))
                .child(
                    v_flex()
                        .w_full()
                        .rounded_sm()
                        .border_1()
                        .border_color(cx.theme().colors().border)
                        .bg(section_bg)
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .pb_2()
                                .size_full()
                                .children(self.children),
                        ),
                )
        } else {
            v_flex()
                .w_full()
                .flex_1()
                .gap_y(DynamicSpacing::Base04.rems(cx))
                .pb_2()
                .when(self.padded, |this| {
                    this.px(DynamicSpacing::Base06.rems(cx) + DynamicSpacing::Base06.rems(cx))
                })
                .children(self.children)
        };

        v_flex()
            .size_full()
            .flex_1()
            .child(
                v_flex()
                    .flex_none()
                    .px(DynamicSpacing::Base12.rems(cx))
                    .children(self.header)
                    .when_some(self.meta, |this, meta| {
                        this.child(Label::new(meta).size(LabelSize::Small).color(Color::Muted))
                    }),
            )
            .child(children)
            // fill any leftover space
            .child(div().flex().flex_1())
    }
}

#[derive(IntoElement)]
pub struct SectionHeader {
    /// The label of the header.
    label: SharedString,
    /// A slot for content that appears after the label, usually on the other side of the header.
    /// This might be a button, a disclosure arrow, a face pile, etc.
    end_slot: Option<AnyElement>,
}

impl SectionHeader {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            end_slot: None,
        }
    }

    pub fn end_slot<E: IntoElement>(mut self, end_slot: impl Into<Option<E>>) -> Self {
        self.end_slot = end_slot.into().map(IntoElement::into_any_element);
        self
    }
}

impl RenderOnce for SectionHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .id(self.label.clone())
            .w_full()
            .px(DynamicSpacing::Base08.rems(cx))
            .child(
                div()
                    .h_7()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .gap(DynamicSpacing::Base04.rems(cx))
                    .child(
                        div().flex_1().child(
                            Label::new(self.label.clone())
                                .size(LabelSize::Small)
                                .into_element(),
                        ),
                    )
                    .child(h_flex().children(self.end_slot)),
            )
    }
}

impl From<SharedString> for SectionHeader {
    fn from(val: SharedString) -> Self {
        SectionHeader::new(val)
    }
}

impl From<&'static str> for SectionHeader {
    fn from(val: &'static str) -> Self {
        let label: SharedString = val.into();
        SectionHeader::new(label)
    }
}

/// Canonical dialog widths from 07 §7 & 05 A-29.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModalSize {
    /// 400px — compact confirmations and Eclipse dialogs.
    #[default]
    Small,
    /// 520px — standard forms and multi-item confirmations.
    Medium,
    /// 640px — complex pickers and multi-section dialogs.
    Large,
}

impl ModalSize {
    /// Returns the dialog container width in pixels.
    pub fn width(self) -> Pixels {
        match self {
            Self::Small => px(400.0),
            Self::Medium => px(520.0),
            Self::Large => px(640.0),
        }
    }
}

/// Canonical dialog variants from 05 A-29 & 07 §7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModalVariant {
    /// Form or settings dialog with standard scrim.
    #[default]
    Standard,
    /// Reversible confirmation (e.g. unsaved tab close — never uses Eclipse).
    Confirm,
    /// Irreversible destructive confirmation (Eclipse scrim, `DangerSolid`, default focus on Cancel).
    EclipseConfirm,
}

/// Which button receives default focus when a dialog opens (07 §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalDefaultFocus {
    Primary,
    Cancel,
}

impl ModalVariant {
    /// Resolves the backdrop scrim color for this variant from [`theme::MoonColors`].
    pub fn scrim_color(self, cx: &App) -> Hsla {
        match self {
            Self::Standard | Self::Confirm => cx.theme().moon().scrim_default,
            Self::EclipseConfirm => cx.theme().moon().scrim_eclipse,
        }
    }

    /// Returns the canonical confirm button style for this variant (07 §7).
    pub fn confirm_button_style(self) -> ButtonStyle {
        match self {
            Self::Standard | Self::Confirm => ButtonStyle::PrimaryHuman,
            Self::EclipseConfirm => ButtonStyle::DangerSolid,
        }
    }

    /// Returns which action receives default keyboard focus (07 §7: Cancel for destructive/confirm).
    pub fn default_focus(self) -> ModalDefaultFocus {
        match self {
            Self::Standard => ModalDefaultFocus::Primary,
            Self::Confirm | Self::EclipseConfirm => ModalDefaultFocus::Cancel,
        }
    }
}

pub const MODAL_MAX_VISIBLE_ITEMS: usize = 3;

pub fn modal_affected_items_summary<T>(items: &[T]) -> (&[T], usize) {
    let visible_count = items.len().min(MODAL_MAX_VISIBLE_ITEMS);
    (
        &items[..visible_count],
        items.len().saturating_sub(visible_count),
    )
}

/// Preserve a readable list when the user opts into native system prompts.
pub fn eclipse_detail(items: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let mut detail = ui_text::text!("This can't be undone.").to_string();
    for item in items {
        detail.push_str("\n• ");
        detail.push_str(&item.as_ref().replace(['\n', '\r'], " "));
    }
    detail
}

#[derive(IntoElement)]
struct EclipseLabel {
    label: SharedString,
    destructive: bool,
    focused: bool,
    enabled: bool,
}

impl RenderOnce for EclipseLabel {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        h_flex()
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if !self.enabled {
                colors.text_disabled
            } else if self.destructive {
                cx.theme().moon().text_on_agent
            } else {
                colors.text
            })
            .gap(px(if self.destructive { 4. } else { 8. }))
            .child(self.label)
            .map(|row| {
                if self.destructive {
                    row.child(div().text_size(px(11.)).child("⌘⌫"))
                } else {
                    row.child(crate::Kbd::new("esc"))
                }
            })
            .when(self.focused, |row| {
                row.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(colors.border_focused),
                )
            })
    }
}

/// Moon-styled dialog surface supporting `Standard`, `Confirm`, and `EclipseConfirm` (05 A-29 & 07 §7).
#[derive(IntoElement)]
pub struct MoonDialog {
    id: ElementId,
    variant: ModalVariant,
    size: ModalSize,
    title: SharedString,
    subtitle: Option<SharedString>,
    body_text: Option<SharedString>,
    affected_items: Vec<SharedString>,
    children: SmallVec<[AnyElement; 2]>,
    footer_start: Option<AnyElement>,
    footer_actions: SmallVec<[AnyElement; 3]>,
    scale: f32,
    show_scrim: bool,
    show_dismiss: bool,
}

impl MoonDialog {
    /// Creates a new [`MoonDialog`] with [`ModalVariant::Standard`] and [`ModalSize::Small`].
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            variant: ModalVariant::Standard,
            size: ModalSize::Small,
            title: title.into(),
            subtitle: None,
            body_text: None,
            affected_items: Vec::new(),
            children: SmallVec::new(),
            footer_start: None,
            footer_actions: SmallVec::new(),
            scale: 1.,
            show_scrim: false,
            show_dismiss: true,
        }
    }

    /// Creates an irreversible [`ModalVariant::EclipseConfirm`] dialog with canonical `Cancel` (default)
    /// and `DangerSolid` destructive confirm actions (05 A-29 & 07 §7).
    pub fn eclipse_confirm(
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        confirm_label: impl Into<SharedString>,
        on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self::eclipse_actions(id, title, confirm_label, true, true, on_cancel, on_confirm)
    }

    pub fn eclipse_actions(
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        confirm_label: impl Into<SharedString>,
        cancel_focused: bool,
        enabled: bool,
        on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        let id = id.into();
        let cancel_label = ui_text::text!("Cancel");
        let confirm_label = confirm_label.into();
        let cancel = crate::ButtonLike::new((id.clone(), "cancel"))
            .style(ButtonStyle::Secondary)
            .size(ButtonSize::Medium)
            .aria_label(cancel_label.clone())
            .aria_keyshortcuts("Escape")
            .child(EclipseLabel {
                label: cancel_label,
                destructive: false,
                focused: cancel_focused,
                enabled: true,
            })
            .on_click(on_cancel);
        let confirm = crate::ButtonLike::new((id.clone(), "confirm"))
            .style(ButtonStyle::DangerSolid)
            .size(ButtonSize::Medium)
            .aria_label(confirm_label.clone())
            .aria_keyshortcuts("Meta+Backspace")
            .disabled(!enabled)
            .child(EclipseLabel {
                label: confirm_label,
                destructive: true,
                focused: !cancel_focused && enabled,
                enabled,
            })
            .on_click(on_confirm);
        Self::new(id, title)
            .variant(ModalVariant::EclipseConfirm)
            .show_dismiss(false)
            .footer_action(cancel)
            .footer_action(confirm)
    }

    pub fn entrance(mut self, elapsed: std::time::Duration, window: &mut Window, cx: &App) -> Div {
        let reduced = cx.reduce_motion();
        let progress = if reduced {
            (elapsed.as_secs_f32() / crate::MoonDuration::REDUCED.as_secs_f32()).min(1.)
        } else {
            crate::moon_ease_progress(
                elapsed.saturating_sub(crate::MoonDuration::PHASE_STEP * 2),
                crate::MoonDuration::SMOOTH,
            )
        };
        if progress < 1. {
            window.request_animation_frame();
        }
        let remaining = if reduced { 0. } else { 1. - progress };
        self.scale = 1. - 0.02 * remaining;
        div()
            .relative()
            .top(px(8. * remaining))
            .opacity(progress)
            .child(self)
    }

    /// Creates a standard unsaved-file confirmation dialog (never Eclipse, 07 §7).
    pub fn unsaved_confirm(
        id: impl Into<ElementId>,
        file_name: &str,
        on_save: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_dont_save: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        let id = id.into();
        let dont_save_button = Button::new((id.clone(), "dont-save"), "Don't save")
            .style(ButtonStyle::Danger)
            .size(ButtonSize::Medium)
            .on_click(on_dont_save)
            .into_any_element();
        let cancel_button = Button::new((id.clone(), "cancel"), "Cancel")
            .style(ButtonStyle::Secondary)
            .size(ButtonSize::Medium)
            .on_click(on_cancel)
            .into_any_element();
        let save_button = Button::new((id.clone(), "save"), "Save")
            .style(ButtonStyle::PrimaryHuman)
            .size(ButtonSize::Medium)
            .on_click(on_save)
            .into_any_element();

        Self::new(id, format!("Save changes to {file_name}?"))
            .variant(ModalVariant::Confirm)
            .size(ModalSize::Small)
            .footer_start(dont_save_button)
            .footer_action(cancel_button)
            .footer_action(save_button)
    }

    /// Sets the dialog variant (`Standard`, `Confirm`, or `EclipseConfirm`).
    pub fn variant(mut self, variant: ModalVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Sets the dialog width preset (`Small` 400px, `Medium` 520px, `Large` 640px).
    pub fn size(mut self, size: ModalSize) -> Self {
        self.size = size;
        self
    }

    /// Sets an optional subtitle beneath the title.
    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// Sets the primary descriptive body text.
    pub fn body(mut self, text: impl Into<SharedString>) -> Self {
        self.body_text = Some(text.into());
        self
    }

    /// Lists affected targets (e.g. file paths); capped at three rows.
    pub fn affected_items(
        mut self,
        items: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        self.affected_items = items.into_iter().map(Into::into).collect();
        self
    }

    /// Wraps the dialog in its canonical theme scrim backdrop when `true`.
    pub fn show_scrim(mut self, show: bool) -> Self {
        self.show_scrim = show;
        self
    }

    /// Controls visibility of the top-right dismiss icon button.
    pub fn show_dismiss(mut self, show: bool) -> Self {
        self.show_dismiss = show;
        self
    }

    /// Sets the left-aligned footer slot (e.g. checkbox or destructive ghost action).
    pub fn footer_start(mut self, element: impl IntoElement) -> Self {
        self.footer_start = Some(element.into_any_element());
        self
    }

    /// Appends a right-aligned action button to the footer.
    pub fn footer_action(mut self, element: impl IntoElement) -> Self {
        self.footer_actions.push(element.into_any_element());
        self
    }
}

impl ParentElement for MoonDialog {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for MoonDialog {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let moon = theme.moon();
        let moon_tokens = theme.moon_tokens();
        let colors = theme.colors();
        let high_contrast = moon_tokens.high_contrast;
        let border_color = if high_contrast {
            moon.border_control
        } else {
            colors.border
        };

        let shadows = crate::moon_elevated_shadows(crate::MoonElevationLevel::E4, cx);

        let (visible_items, overflow_count) = modal_affected_items_summary(&self.affected_items);
        let is_eclipse = self.variant == ModalVariant::EclipseConfirm;
        let dialog_role = if is_eclipse {
            Role::AlertDialog
        } else {
            Role::Dialog
        };

        let container = v_flex()
            .id(self.id)
            .role(dialog_role)
            .aria_label(self.title.clone())
            .w(self.size.width() * self.scale)
            .max_w_full()
            .rounded(px(14.0))
            .bg(moon.surface_elevated)
            .border(moon_tokens.border_width)
            .border_color(border_color)
            .when(!shadows.is_empty(), |this| this.shadow(shadows))
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px(px(24.0))
                    .pt(px(20.0 * self.scale))
                    .pb(px(6.0))
                    .gap(px(8.0))
                    .items_start()
                    .justify_between()
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(16.))
                                            .line_height(px(24. * self.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors.text)
                                            .child(self.title),
                                    )
                                    .when_some(self.subtitle, |this, subtitle| {
                                        this.child(
                                            Label::new(subtitle)
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        )
                                    }),
                            ),
                    )
                    .when(self.show_dismiss, |this| {
                        this.child(
                            IconButton::new("moon-dialog-dismiss", IconName::Close)
                                .icon_size(IconSize::Small)
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(menu::Cancel.boxed_clone(), cx);
                                }),
                        )
                    }),
            )
            .child(
                v_flex()
                    .w_full()
                    .px(px(24.0))
                    .pb(px(16.0 * self.scale))
                    .gap(px(8.0))
                    .when_some(self.body_text, |this, text| {
                        this.child(
                            div()
                                .text_size(px(13.0))
                                .line_height(px(20. * self.scale))
                                .text_color(colors.text_muted)
                                .child(text),
                        )
                    })
                    .when(!visible_items.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .w_full()
                                .font_buffer(cx)
                                .text_size(px(12.))
                                .line_height(px(18. * self.scale))
                                .text_color(colors.text_muted)
                                .children(visible_items.iter().enumerate().map(|(index, item)| {
                                    h_flex()
                                        .child(div().w(px(18.)).child(" •"))
                                        .child(div().min_w_0().truncate().child(item.clone()))
                                        .when(
                                            index + 1 == visible_items.len() && overflow_count > 0,
                                            |row| {
                                                row.child(div().flex_none().child(ui_text::text!(
                                                    " · +{count} more",
                                                    count = overflow_count
                                                )))
                                            },
                                        )
                                })),
                        )
                    })
                    .children(self.children),
            )
            .when(
                self.footer_start.is_some() || !self.footer_actions.is_empty(),
                |this| {
                    this.child(
                        h_flex()
                            .w_full()
                            .px(px(24.0))
                            .pb(px(20.0 * self.scale))
                            .justify_between()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div().when_some(self.footer_start, |this, slot| this.child(slot)),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .children(self.footer_actions),
                            ),
                    )
                },
            );

        if self.show_scrim {
            let scrim = self.variant.scrim_color(cx);
            h_flex()
                .w_full()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .bg(scrim)
                .child(container)
                .into_any_element()
        } else {
            container.into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ButtonStyle, ModalDefaultFocus, ModalSize, ModalVariant, modal_affected_items_summary,
    };
    use gpui::px;
    use theme::ActiveTheme;

    #[test]
    fn modal_sizes_variants_and_item_overflow_follow_07_and_05() {
        assert_eq!(ModalSize::Small.width(), px(400.0));
        assert_eq!(ModalSize::Medium.width(), px(520.0));
        assert_eq!(ModalSize::Large.width(), px(640.0));

        assert_eq!(
            ModalVariant::Confirm.confirm_button_style(),
            ButtonStyle::PrimaryHuman
        );
        assert_eq!(
            ModalVariant::EclipseConfirm.confirm_button_style(),
            ButtonStyle::DangerSolid
        );
        assert_eq!(
            ModalVariant::EclipseConfirm.default_focus(),
            ModalDefaultFocus::Cancel
        );
        assert_eq!(
            ModalVariant::Confirm.default_focus(),
            ModalDefaultFocus::Cancel
        );

        let items = ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "f.rs", "g.rs"];
        let (visible, overflow) = modal_affected_items_summary(&items);
        assert_eq!(visible.len(), 3);
        assert_eq!(overflow, 4);

        let few = ["a.rs", "b.rs"];
        let (visible_few, overflow_few) = modal_affected_items_summary(&few);
        assert_eq!(visible_few.len(), 2);
        assert_eq!(overflow_few, 0);
    }

    #[gpui::test]
    fn modal_scrims_resolve_for_all_three_moon_themes(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            theme_settings::load_user_theme(
                &theme::ThemeRegistry::global(cx),
                include_bytes!("../../../../assets/themes/moon/moon.json"),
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

                assert_eq!(
                    ModalVariant::Standard.scrim_color(cx),
                    cx.theme().moon().scrim_default
                );
                assert_eq!(
                    ModalVariant::Confirm.scrim_color(cx),
                    cx.theme().moon().scrim_default
                );
                assert_eq!(
                    ModalVariant::EclipseConfirm.scrim_color(cx),
                    cx.theme().moon().scrim_eclipse
                );
            });
        }
    }
}
