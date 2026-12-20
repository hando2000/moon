use std::{
    borrow::Cow,
    fs as std_fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use collections::{HashMap, HashSet};
use gpui::{
    App, AppContext as _, Context, Decorations, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, InteractiveElement as _, IntoElement, MouseButton, ParentElement,
    Pixels, PromptButton, PromptHandle, PromptLevel, PromptResponse, RenderablePromptHandle,
    ScrollHandle, SharedString, Styled, WeakEntity, Window, div, px,
};
use project::{
    WorktreeId,
    trusted_worktrees::{PathTrust, RemoteHostLocation, TrustedWorktrees},
    worktree_store::WorktreeStore,
};
use settings::Settings;
use smallvec::SmallVec;
use theme::{ActiveTheme, ClientDecorationsExt};
use ui::{
    Button, ButtonSize, ButtonStyle, Checkbox, FluentBuilder, Icon, IconName, IconSize, Label,
    LabelSize, ModalDefaultFocus, ModalSize, ModalVariant, MoonDialog, MoonDuration, MoonEasing,
    ToggleState, WithScrollbar, h_flex, prelude::*, v_flex,
};
use ui_input::InputField;
use util::paths::PathStyle;

use crate::{DismissDecision, ModalView, ToggleWorktreeSecurity, WorkspaceSettings};

/// Initializes Moon's built-in dialog prompt builder when `use_system_prompts` is disabled
/// (the macOS default per 07 §7).
pub fn init(cx: &mut App) {
    if !cx.has_global::<settings::SettingsStore>() {
        return;
    }
    let use_system = WorkspaceSettings::try_get(cx)
        .map(|settings| settings.use_system_prompts)
        .unwrap_or(false);
    if !use_system || cfg!(any(target_os = "linux", target_os = "freebsd")) {
        cx.set_prompt_builder(moon_prompt_builder);
    }
}

/// Samples dialog backdrop scrim opacity progress (`0.0..=1.0`) for enter transitions (07 §7).
///
/// - `EclipseConfirm`: `400ms` (`MoonDuration::SLOW`) with `MoonEasing::Eclipse`
/// - `Standard`/`Confirm`: `240ms` (`MoonDuration::SMOOTH`) with `MoonEasing::MoonEase`
/// - Reduce Motion: `120ms` (`MoonDuration::REDUCED_CROSSFADE`) linear fade
pub fn sample_dialog_scrim_opacity(
    elapsed: Duration,
    variant: ModalVariant,
    reduce_motion: bool,
) -> Option<f32> {
    let duration = if reduce_motion {
        MoonDuration::REDUCED_CROSSFADE
    } else if variant == ModalVariant::EclipseConfirm {
        MoonDuration::SLOW
    } else {
        MoonDuration::SMOOTH
    };
    if elapsed >= duration || duration.is_zero() {
        return None;
    }
    let raw_t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    let eased = if reduce_motion {
        raw_t
    } else if variant == ModalVariant::EclipseConfirm {
        MoonEasing::Eclipse.curve()(raw_t)
    } else {
        MoonEasing::MoonEase.curve()(raw_t)
    };
    Some(eased.clamp(0.0, 1.0))
}

// ---------------------------------------------------------------------------
// Prompt builder replacing macOS NSAlert (07 §7, 04 C.13.1-C.13.2)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptButtonPlan {
    pub variant: ModalVariant,
    pub size: ModalSize,
    pub default_action_index: usize,
    pub cancel_action_index: Option<usize>,
    pub secondary_confirm_index: Option<usize>,
    pub left_slot_index: Option<usize>,
    pub button_styles: Vec<ButtonStyle>,
}

fn label_looks_save(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    lower == "save" || lower == "save all" || lower == "lưu" || lower == "lưu tất cả"
}

fn label_looks_destructive(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    lower.contains("discard")
        || lower.contains("don't save")
        || lower.contains("do not save")
        || lower.contains("without saving")
        || lower.contains("delete")
        || lower.contains("remove")
        || lower.contains("reset")
        || lower.contains("overwrite")
        || lower.contains("huỷ")
        || lower.contains("xoá")
        || lower.contains("không lưu")
}

/// Classifies prompt actions into Moon's canonical dialog variant, focus default, and button styles.
pub fn plan_prompt_buttons(
    level: PromptLevel,
    detail: Option<&str>,
    actions: &[PromptButton],
) -> PromptButtonPlan {
    let variant = match level {
        PromptLevel::Critical => ModalVariant::EclipseConfirm,
        PromptLevel::Warning | PromptLevel::Info => ModalVariant::Confirm,
    };

    let size = match detail {
        Some(text) if text.len() > 160 || text.lines().count() > 4 => ModalSize::Medium,
        _ => ModalSize::Small,
    };

    let cancel_action_index = actions.iter().position(PromptButton::is_cancel);
    let is_unsaved_confirm = variant != ModalVariant::EclipseConfirm
        && actions.len() == 3
        && actions.first().is_some_and(|b| label_looks_save(b.label()))
        && actions
            .get(1)
            .is_some_and(|b| label_looks_destructive(b.label()))
        && cancel_action_index == Some(2);

    let mut button_styles = Vec::with_capacity(actions.len());
    let mut left_slot_index = None;
    let mut secondary_confirm_index = None;

    if variant == ModalVariant::EclipseConfirm {
        let primary_destructive = actions
            .iter()
            .enumerate()
            .find(|(ix, _)| Some(*ix) != cancel_action_index)
            .map(|(ix, _)| ix);
        secondary_confirm_index = primary_destructive;
        for (ix, _) in actions.iter().enumerate() {
            if Some(ix) == cancel_action_index {
                button_styles.push(ButtonStyle::Secondary);
            } else if Some(ix) == primary_destructive {
                button_styles.push(ButtonStyle::DangerSolid);
            } else {
                button_styles.push(ButtonStyle::Secondary);
            }
        }
    } else if is_unsaved_confirm {
        // 07 §7: Save (PrimaryHuman, Enter) · Don't save (Danger ghost, Cmd+Backspace) · Cancel (Esc).
        left_slot_index = Some(1);
        secondary_confirm_index = Some(1);
        button_styles.push(ButtonStyle::PrimaryHuman);
        button_styles.push(ButtonStyle::Danger);
        button_styles.push(ButtonStyle::Secondary);
    } else {
        for (ix, button) in actions.iter().enumerate() {
            if Some(ix) == cancel_action_index {
                button_styles.push(ButtonStyle::Secondary);
            } else if label_looks_destructive(button.label()) {
                if secondary_confirm_index.is_none() {
                    secondary_confirm_index = Some(ix);
                }
                button_styles.push(ButtonStyle::Danger);
            } else if ix == 0 {
                button_styles.push(ButtonStyle::PrimaryHuman);
            } else {
                button_styles.push(ButtonStyle::Secondary);
            }
        }
    }

    // 07 §7: Destructive / Eclipse dialogs ALWAYS default focus to Cancel; unsaved-file confirm
    // defaults focus to Save (the safe human choice). Other dialogs with a Cancel action also
    // default to Cancel to prevent accidental confirmation.
    let default_action_index = if variant == ModalVariant::EclipseConfirm {
        cancel_action_index.unwrap_or(0)
    } else if is_unsaved_confirm {
        0
    } else {
        cancel_action_index.unwrap_or(0)
    };

    PromptButtonPlan {
        variant,
        size,
        default_action_index,
        cancel_action_index,
        secondary_confirm_index,
        left_slot_index,
        button_styles,
    }
}

/// GPUI [`PromptBuilder`] rendering Moon dialogs in place of native macOS `NSAlert` (07 §7).
pub fn moon_prompt_builder(
    level: PromptLevel,
    message: &str,
    detail: Option<&str>,
    actions: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let renderer = cx.new(|cx| MoonPromptDialog::new(level, message, detail, actions, cx));
    handle.with_view(renderer, window, cx)
}

pub struct MoonPromptDialog {
    title: SharedString,
    detail: Option<SharedString>,
    actions: Vec<SharedString>,
    plan: PromptButtonPlan,
    active_action_index: usize,
    focus_handle: FocusHandle,
    opened_at: Instant,
}

impl MoonPromptDialog {
    fn build_dialog(&self, cx: &Context<Self>) -> MoonDialog {
        if self.plan.variant == ModalVariant::EclipseConfirm
            && self.plan.cancel_action_index == Some(1)
            && let [confirm, cancel] = self.actions.as_slice()
            && cancel == &ui_text::text!("Cancel")
        {
            let on_cancel = cx.listener(|_, _, _, cx| cx.emit(PromptResponse(1)));
            let on_confirm = cx.listener(|_, _, _, cx| cx.emit(PromptResponse(0)));
            let mut dialog = if self.active_action_index == 1 {
                MoonDialog::eclipse_confirm(
                    "moon-prompt-dialog",
                    self.title.clone(),
                    confirm.clone(),
                    on_cancel,
                    on_confirm,
                )
            } else {
                MoonDialog::eclipse_actions(
                    "moon-prompt-dialog",
                    self.title.clone(),
                    confirm.clone(),
                    false,
                    true,
                    on_cancel,
                    on_confirm,
                )
            };
            if let Some(detail) = &self.detail {
                let mut parts = detail.split("\n• ");
                if let Some(body) = parts.next() {
                    dialog = dialog.body(body.to_owned());
                }
                dialog = dialog.affected_items(parts.map(str::to_owned));
            }
            return dialog;
        }

        let mut dialog = MoonDialog::new("moon-prompt-dialog", self.title.clone())
            .variant(self.plan.variant)
            .size(self.plan.size)
            .show_dismiss(
                self.plan.cancel_action_index.is_some()
                    && self.plan.variant != ModalVariant::EclipseConfirm,
            );

        if let Some(detail) = &self.detail {
            dialog = dialog.body(detail.clone());
        }

        // Render left slot (e.g. "Don't save" danger ghost in unsaved confirm).
        if let Some(left_ix) = self.plan.left_slot_index
            && let Some(label) = self.actions.get(left_ix)
        {
            let style = self
                .plan
                .button_styles
                .get(left_ix)
                .copied()
                .unwrap_or(ButtonStyle::Danger);
            let focused = left_ix == self.active_action_index;
            dialog = dialog.footer_start(
                Button::new(("prompt-action", left_ix), label.clone())
                    .style(style)
                    .size(ButtonSize::Medium)
                    .toggle_state(focused)
                    .tab_index(left_ix as isize)
                    .on_click(cx.listener(move |_, _, _window, cx| {
                        cx.emit(PromptResponse(left_ix));
                    })),
            );
        }

        // Order right-side actions with Cancel before the primary/destructive confirm button.
        let mut right_indices: Vec<usize> = (0..self.actions.len())
            .filter(|ix| Some(*ix) != self.plan.left_slot_index)
            .collect();
        if let Some(cancel_ix) = self.plan.cancel_action_index
            && let Some(pos) = right_indices.iter().position(|&ix| ix == cancel_ix)
        {
            right_indices.remove(pos);
            right_indices.insert(0, cancel_ix);
        }

        for ix in right_indices {
            let Some(label) = self.actions.get(ix) else {
                continue;
            };
            let style = self
                .plan
                .button_styles
                .get(ix)
                .copied()
                .unwrap_or(ButtonStyle::Secondary);
            let focused = ix == self.active_action_index;
            dialog = dialog.footer_action(
                Button::new(("prompt-action", ix), label.clone())
                    .style(style)
                    .size(ButtonSize::Medium)
                    .toggle_state(focused)
                    .tab_index(ix as isize)
                    .on_click(cx.listener(move |_, _, _window, cx| {
                        cx.emit(PromptResponse(ix));
                    })),
            );
        }

        dialog
    }

    pub fn new(
        level: PromptLevel,
        message: &str,
        detail: Option<&str>,
        actions: &[PromptButton],
        cx: &mut Context<Self>,
    ) -> Self {
        let plan = plan_prompt_buttons(level, detail, actions);
        let active_action_index = plan.default_action_index;
        Self {
            title: SharedString::from(message.to_string()),
            detail: detail
                .filter(|text| !text.trim().is_empty())
                .map(|text| SharedString::from(text.to_string())),
            actions: actions
                .iter()
                .map(|button| SharedString::from(button.label().to_string()))
                .collect(),
            plan,
            active_action_index,
            focus_handle: cx.focus_handle(),
            opened_at: cx.background_executor().now(),
        }
    }

    pub fn variant(&self) -> ModalVariant {
        self.plan.variant
    }

    pub fn size(&self) -> ModalSize {
        self.plan.size
    }

    pub fn active_action_index(&self) -> usize {
        self.active_action_index
    }

    pub fn key_context_name(&self) -> &'static str {
        if self.plan.variant == ModalVariant::EclipseConfirm {
            "EclipseDialog"
        } else {
            "ConfirmDialog"
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.actions.is_empty() {
            cx.emit(PromptResponse(self.active_action_index));
        }
    }

    fn secondary_confirm(
        &mut self,
        _: &menu::SecondaryConfirm,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.plan.secondary_confirm_index {
            cx.emit(PromptResponse(index));
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.plan.cancel_action_index {
            cx.emit(PromptResponse(index));
        }
    }

    fn select_next(&mut self, _: &menu::SelectNext, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.actions.is_empty() {
            self.active_action_index = (self.active_action_index + 1) % self.actions.len();
            cx.notify();
        }
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.actions.is_empty() {
            self.active_action_index = if self.active_action_index == 0 {
                self.actions.len() - 1
            } else {
                self.active_action_index - 1
            };
            cx.notify();
        }
    }
}

impl EventEmitter<PromptResponse> for MoonPromptDialog {}

impl Focusable for MoonPromptDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MoonPromptDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();
        let scrim_progress = sample_dialog_scrim_opacity(
            now.saturating_duration_since(self.opened_at),
            self.plan.variant,
            reduce_motion,
        );
        let scrim_factor = match scrim_progress {
            Some(factor) => {
                window.request_animation_frame();
                factor
            }
            None => 1.0,
        };

        let dialog = self.build_dialog(cx);
        let dialog = if self.plan.variant == ModalVariant::EclipseConfirm {
            dialog.entrance(now.saturating_duration_since(self.opened_at), window, cx)
        } else {
            div().opacity(scrim_factor).child(dialog)
        };
        let decorations = window.window_decorations();
        let inset = window.client_inset().unwrap_or(Pixels::ZERO);
        let scrim = self.plan.variant.scrim_color(cx).opacity(scrim_factor);

        div().size_full().child(
            v_flex()
                .id("moon-prompt-scrim")
                .occlude()
                .absolute()
                .inset_0()
                .bg(scrim)
                .key_context(self.key_context_name())
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(Self::confirm))
                .on_action(cx.listener(Self::secondary_confirm))
                .on_action(cx.listener(Self::cancel))
                .on_action(cx.listener(Self::select_next))
                .on_action(cx.listener(Self::select_previous))
                .on_key_down(
                    cx.listener(|this, event: &gpui::KeyDownEvent, _window, cx| {
                        if event.keystroke.key == "tab" && event.keystroke.modifiers.shift {
                            this.select_previous(&menu::SelectPrevious, _window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if event.keystroke.modifiers.modified() {
                            return;
                        }
                        match event.keystroke.key.as_str() {
                            "tab" | "right" => {
                                this.select_next(&menu::SelectNext, _window, cx);
                                cx.stop_propagation();
                            }
                            "left" => {
                                this.select_previous(&menu::SelectPrevious, _window, cx);
                                cx.stop_propagation();
                            }
                            _ => {}
                        }
                    }),
                )
                .map(|this| match decorations {
                    Decorations::Server => this,
                    Decorations::Client { tiling } => this
                        .when(!tiling.top, |this| this.top(inset))
                        .when(!tiling.bottom, |this| this.bottom(inset))
                        .when(!tiling.left, |this| this.left(inset))
                        .when(!tiling.right, |this| this.right(inset))
                        .rounded_client_corners(tiling),
                })
                .items_center()
                .justify_center()
                .p(px(24.0))
                .child(dialog),
        )
    }
}

// ---------------------------------------------------------------------------
// Reusable ModalView dialogs: ConfirmDialog & EclipseDialog (07 §7, 04 C.13)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogFocus {
    Cancel,
    Primary,
    SecondaryDanger,
}

type DialogCallback = Box<dyn FnMut(&mut Window, &mut App) + 'static>;

/// Standard / confirmation modal dialog (S 400 / M 520 / L 640, `scrim_default`, never Eclipse).
pub struct ConfirmDialog {
    title: SharedString,
    subtitle: Option<SharedString>,
    body: Option<SharedString>,
    size: ModalSize,
    confirm_label: SharedString,
    cancel_label: SharedString,
    secondary_danger_label: Option<SharedString>,
    focused_action: DialogFocus,
    focus_handle: FocusHandle,
    opened_at: Instant,
    on_confirm: Option<DialogCallback>,
    on_secondary_danger: Option<DialogCallback>,
    on_cancel: Option<DialogCallback>,
}

impl ConfirmDialog {
    pub fn new(
        title: impl Into<SharedString>,
        confirm_label: impl Into<SharedString>,
        on_confirm: impl FnMut(&mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            body: None,
            size: ModalSize::Small,
            confirm_label: confirm_label.into(),
            cancel_label: ui_text::text!("Cancel"),
            secondary_danger_label: None,
            focused_action: DialogFocus::Cancel,
            focus_handle: cx.focus_handle(),
            opened_at: cx.background_executor().now(),
            on_confirm: Some(Box::new(on_confirm)),
            on_secondary_danger: None,
            on_cancel: None,
        }
    }

    /// Canonical unsaved-tab close confirmation (07 §7 & 04 C.13.1 — never uses Eclipse).
    pub fn unsaved_changes(
        file_name: &str,
        on_save: impl FnMut(&mut Window, &mut App) + 'static,
        on_dont_save: impl FnMut(&mut Window, &mut App) + 'static,
        on_cancel: impl FnMut(&mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut dialog = Self::new(
            ui_text::text!("Save changes to {file}?", file = file_name),
            ui_text::text!("Save"),
            on_save,
            cx,
        );
        dialog.body = Some(ui_text::text!(
            "Your changes will be lost if you don't save them."
        ));
        dialog.secondary_danger_label = Some(ui_text::text!("Don't save"));
        dialog.on_secondary_danger = Some(Box::new(on_dont_save));
        dialog.on_cancel = Some(Box::new(on_cancel));
        // 07 §7: Save is the safe primary choice (Enter = Save, Cmd+Backspace = Don't save, Esc = Cancel).
        dialog.focused_action = DialogFocus::Primary;
        dialog
    }

    pub fn size(mut self, size: ModalSize) -> Self {
        self.size = size;
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn body(mut self, body: impl Into<SharedString>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub fn cancel_label(mut self, label: impl Into<SharedString>) -> Self {
        self.cancel_label = label.into();
        self
    }

    pub fn on_cancel(mut self, callback: impl FnMut(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Box::new(callback));
        self
    }

    pub fn default_focus(mut self, focus: ModalDefaultFocus) -> Self {
        self.focused_action = match focus {
            ModalDefaultFocus::Primary => DialogFocus::Primary,
            ModalDefaultFocus::Cancel => DialogFocus::Cancel,
        };
        self
    }

    pub fn focused_action(&self) -> DialogFocus {
        self.focused_action
    }

    pub fn trigger_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut callback) = self.on_confirm.take() {
            callback(window, cx);
        }
        cx.emit(DismissEvent);
    }

    pub fn trigger_secondary_danger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut callback) = self.on_secondary_danger.take() {
            callback(window, cx);
            cx.emit(DismissEvent);
        }
    }

    pub fn trigger_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut callback) = self.on_cancel.take() {
            callback(window, cx);
        }
        cx.emit(DismissEvent);
    }

    fn cycle_focus(&mut self, forward: bool, cx: &mut Context<Self>) {
        let mut order = Vec::with_capacity(3);
        if self.secondary_danger_label.is_some() {
            order.push(DialogFocus::SecondaryDanger);
        }
        order.push(DialogFocus::Cancel);
        order.push(DialogFocus::Primary);
        let current = order
            .iter()
            .position(|&slot| slot == self.focused_action)
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % order.len()
        } else if current == 0 {
            order.len() - 1
        } else {
            current - 1
        };
        self.focused_action = order[next];
        cx.notify();
    }
}

impl EventEmitter<DismissEvent> for ConfirmDialog {}

impl Focusable for ConfirmDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for ConfirmDialog {
    fn render_bare(&self) -> bool {
        true
    }
}

impl Render for ConfirmDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let scrim_factor = match sample_dialog_scrim_opacity(
            now.saturating_duration_since(self.opened_at),
            ModalVariant::Confirm,
            cx.reduce_motion(),
        ) {
            Some(factor) => {
                window.request_animation_frame();
                factor
            }
            None => 1.0,
        };

        let mut dialog = MoonDialog::new("moon-confirm-dialog", self.title.clone())
            .variant(ModalVariant::Confirm)
            .size(self.size);
        if let Some(subtitle) = &self.subtitle {
            dialog = dialog.subtitle(subtitle.clone());
        }
        if let Some(body) = &self.body {
            dialog = dialog.body(body.clone());
        }
        if let Some(danger_label) = &self.secondary_danger_label {
            dialog = dialog.footer_start(
                Button::new("confirm-dialog-secondary-danger", danger_label.clone())
                    .style(ButtonStyle::Danger)
                    .size(ButtonSize::Medium)
                    .toggle_state(self.focused_action == DialogFocus::SecondaryDanger)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.trigger_secondary_danger(window, cx);
                        cx.stop_propagation();
                    })),
            );
        }
        dialog = dialog
            .footer_action(
                Button::new("confirm-dialog-cancel", self.cancel_label.clone())
                    .style(ButtonStyle::Secondary)
                    .size(ButtonSize::Medium)
                    .toggle_state(self.focused_action == DialogFocus::Cancel)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.trigger_cancel(window, cx);
                        cx.stop_propagation();
                    })),
            )
            .footer_action(
                Button::new("confirm-dialog-primary", self.confirm_label.clone())
                    .style(ButtonStyle::PrimaryHuman)
                    .size(ButtonSize::Medium)
                    .toggle_state(self.focused_action == DialogFocus::Primary)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.trigger_confirm(window, cx);
                        cx.stop_propagation();
                    })),
            );

        let scrim = ModalVariant::Confirm.scrim_color(cx).opacity(scrim_factor);

        v_flex()
            .id("confirm-dialog-scrim")
            .occlude()
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .bg(scrim)
            .key_context("ConfirmDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                this.trigger_cancel(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.trigger_secondary_danger(window, cx);
            }))
            .on_action(cx.listener(
                |this, _: &menu::Confirm, window, cx| match this.focused_action {
                    DialogFocus::Primary => this.trigger_confirm(window, cx),
                    DialogFocus::Cancel => this.trigger_cancel(window, cx),
                    DialogFocus::SecondaryDanger => this.trigger_secondary_danger(window, cx),
                },
            ))
            .on_key_down(
                cx.listener(|this, event: &gpui::KeyDownEvent, _window, cx| {
                    if event.keystroke.modifiers.modified() {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "tab" | "right" => {
                            this.cycle_focus(true, cx);
                            cx.stop_propagation();
                        }
                        "left" => {
                            this.cycle_focus(false, cx);
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                }),
            )
            .child(
                div()
                    .opacity(scrim_factor)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(dialog),
            )
    }
}

/// Irreversible destructive confirmation dialog ("Eclipse", 07 §7, 04 C.13.2, D-31).
///
/// Key contract:
/// - `key_context("EclipseDialog")`
/// - Default focus is ALWAYS Cancel (`Enter` cancels; `Esc` cancels)
/// - `⌘⌫` (`menu::SecondaryConfirm`) confirms destructive action when enabled
/// - Confirm button uses `ButtonStyle::DangerSolid`
pub struct EclipseDialog {
    title: SharedString,
    body: Option<SharedString>,
    affected_items: Vec<SharedString>,
    size: ModalSize,
    confirm_label: SharedString,
    required_confirmation_text: Option<SharedString>,
    confirmation_input: Option<Entity<InputField>>,
    focused_action: DialogFocus,
    focus_handle: FocusHandle,
    opened_at: Instant,
    on_confirm: Option<DialogCallback>,
    on_cancel: Option<DialogCallback>,
}

impl EclipseDialog {
    pub fn new(
        title: impl Into<SharedString>,
        confirm_label: impl Into<SharedString>,
        on_confirm: impl FnMut(&mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            title: title.into(),
            body: None,
            affected_items: Vec::new(),
            size: ModalSize::Small,
            confirm_label: confirm_label.into(),
            required_confirmation_text: None,
            confirmation_input: None,
            focused_action: DialogFocus::Cancel,
            focus_handle: cx.focus_handle(),
            opened_at: cx.background_executor().now(),
            on_confirm: Some(Box::new(on_confirm)),
            on_cancel: None,
        }
    }

    pub fn size(mut self, size: ModalSize) -> Self {
        self.size = size;
        self
    }

    pub fn body(mut self, body: impl Into<SharedString>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub fn affected_items(
        mut self,
        items: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        self.affected_items = items.into_iter().map(Into::into).collect();
        self
    }

    pub fn require_confirmation_text(
        mut self,
        expected: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let expected = expected.into();
        let placeholder = format!("Type \"{expected}\" to confirm");
        let input = cx.new(|cx| InputField::new(window, cx, &placeholder));
        self.required_confirmation_text = Some(expected);
        self.confirmation_input = Some(input);
        self
    }

    pub fn on_cancel(mut self, callback: impl FnMut(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Box::new(callback));
        self
    }

    pub fn focused_action(&self) -> DialogFocus {
        self.focused_action
    }

    pub fn can_confirm(&self, cx: &App) -> bool {
        let Some(expected) = &self.required_confirmation_text else {
            return true;
        };
        let Some(input) = &self.confirmation_input else {
            return false;
        };
        input.read(cx).text(cx).trim() == expected.as_ref()
    }

    pub fn set_confirmation_input_text(
        &self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(input) = &self.confirmation_input {
            input.update(cx, |field, cx| field.set_text(text, window, cx));
        }
    }

    pub fn trigger_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_confirm(cx) {
            return;
        }
        if let Some(mut callback) = self.on_confirm.take() {
            callback(window, cx);
        }
        cx.emit(DismissEvent);
    }

    pub fn trigger_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut callback) = self.on_cancel.take() {
            callback(window, cx);
        }
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for EclipseDialog {}

impl Focusable for EclipseDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for EclipseDialog {
    fn render_bare(&self) -> bool {
        true
    }
}

impl Render for EclipseDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let scrim_factor = match sample_dialog_scrim_opacity(
            now.saturating_duration_since(self.opened_at),
            ModalVariant::EclipseConfirm,
            cx.reduce_motion(),
        ) {
            Some(factor) => {
                window.request_animation_frame();
                factor
            }
            None => 1.0,
        };
        let can_confirm = self.can_confirm(cx);

        let mut dialog = MoonDialog::eclipse_actions(
            "moon-eclipse-dialog",
            self.title.clone(),
            self.confirm_label.clone(),
            self.focused_action == DialogFocus::Cancel,
            can_confirm,
            cx.listener(|this, _, window, cx| this.trigger_cancel(window, cx)),
            cx.listener(|this, _, window, cx| this.trigger_confirm(window, cx)),
        )
        .size(self.size);

        if let Some(body) = &self.body {
            dialog = dialog.body(body.clone());
        }
        if !self.affected_items.is_empty() {
            dialog = dialog.affected_items(self.affected_items.iter().cloned());
        }
        if let (Some(expected), Some(input)) =
            (&self.required_confirmation_text, &self.confirmation_input)
        {
            dialog = dialog.child(
                v_flex()
                    .w_full()
                    .gap(px(6.0))
                    .child(
                        Label::new(format!("Type \"{expected}\" to confirm"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(input.clone()),
            );
        }

        let dialog = dialog.entrance(now.saturating_duration_since(self.opened_at), window, cx);
        let scrim = ModalVariant::EclipseConfirm
            .scrim_color(cx)
            .opacity(scrim_factor);

        v_flex()
            .id("eclipse-dialog-scrim")
            .occlude()
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .bg(scrim)
            .key_context("EclipseDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                this.trigger_cancel(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.trigger_confirm(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                // Default focus is Cancel so Enter never triggers destructive confirmation by accident.
                match this.focused_action {
                    DialogFocus::Primary => this.trigger_confirm(window, cx),
                    DialogFocus::Cancel | DialogFocus::SecondaryDanger => {
                        this.trigger_cancel(window, cx)
                    }
                }
            }))
            .on_key_down(
                cx.listener(|this, event: &gpui::KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "tab" && event.keystroke.modifiers.shift {
                        this.focused_action = if this.focused_action == DialogFocus::Cancel {
                            DialogFocus::Primary
                        } else {
                            DialogFocus::Cancel
                        };
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if event.keystroke.modifiers.modified() {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "tab" | "right" | "left" => {
                            this.focused_action = if this.focused_action == DialogFocus::Cancel {
                                DialogFocus::Primary
                            } else {
                                DialogFocus::Cancel
                            };
                            cx.notify();
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                }),
            )
            .child(
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(dialog),
            )
    }
}

// ---------------------------------------------------------------------------
// TrustDialog (UC-10, BR-31, BR-32, AC-10.2, 04 C.13.3)
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct RestrictedPath {
    abs_path: Arc<Path>,
    is_file: bool,
    host: Option<RemoteHostLocation>,
    git_origin: Option<String>,
}

/// Reads the `origin` remote URL from a project's local `.git/config` without spawning git.
/// Handles both standard repositories (`.git/config`) and linked git worktrees (`.git` file
/// containing `gitdir: ...` with optional `commondir`).
pub fn read_git_remote_origin(project_path: &Path) -> Option<String> {
    let git_entry = project_path.join(".git");
    let config_path = if git_entry.is_dir() {
        git_entry.join("config")
    } else if git_entry.is_file() {
        let content = std_fs::read_to_string(&git_entry).ok()?;
        let raw_dir = content
            .lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:"))?
            .trim();
        let git_dir = if Path::new(raw_dir).is_absolute() {
            PathBuf::from(raw_dir)
        } else {
            project_path.join(raw_dir)
        };
        let direct_config = git_dir.join("config");
        if direct_config.is_file() {
            direct_config
        } else {
            let commondir = std_fs::read_to_string(git_dir.join("commondir")).ok()?;
            let common_rel = commondir.trim();
            let common_path = if Path::new(common_rel).is_absolute() {
                PathBuf::from(common_rel)
            } else {
                git_dir.join(common_rel)
            };
            common_path.join("config")
        }
    } else {
        return None;
    };

    let config = std_fs::read_to_string(config_path).ok()?;
    parse_git_origin_url(&config)
}

/// Parses `[remote "origin"]` `url = ...` from git config text.
pub fn parse_git_origin_url(config: &str) -> Option<String> {
    let mut in_origin = false;
    for raw_line in config.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let header = &line[1..line.len() - 1].trim();
            in_origin = header.eq_ignore_ascii_case("remote \"origin\"");
            continue;
        }
        if in_origin
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("url")
        {
            let url = value.trim();
            if !url.is_empty() {
                return Some(url.to_string());
            }
        }
    }
    None
}

/// Canonical bullet points explaining what Restricted mode blocks (UC-10, BR-31, BR-32, 04 C.13.3).
pub fn trust_dialog_blocked_items() -> [SharedString; 4] {
    [
        ui_text::text!("Agents can read, edit and run commands"),
        ui_text::text!("Agent rule files (CLAUDE.md, AGENTS.md) can load into agent context"),
        ui_text::text!("Tasks and language servers can execute scripts"),
        ui_text::text!("Extensions and project settings declared by the project can load"),
    ]
}

/// Which button currently holds keyboard focus in [`TrustDialog`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustDialogFocus {
    /// Safe default per 04 C.13.3 (`Enter` and `Esc` stay in Restricted mode).
    StayRestricted,
    /// Explicit opt-in to trust the folder (`Trust folder`, Selene `PrimaryHuman`).
    TrustFolder,
}

/// Moon Security / Trust dialog shown when opening an unrecognized folder (UC-10, 04 C.13.3).
///
/// Uses [`ModalSize::Medium`] (520px), [`ModalVariant::Confirm`] (`scrim_default`, never Eclipse),
/// surfaces the folder path and Git remote origin, lists all blocked capabilities including
/// agents and agent rule files, and keeps default focus on the safe `"Stay in Restricted mode"`
/// action.
pub struct TrustDialog {
    restricted_paths: HashMap<WorktreeId, RestrictedPath>,
    home_dir: Option<PathBuf>,
    trust_parents: bool,
    worktree_store: WeakEntity<WorktreeStore>,
    remote_host: Option<RemoteHostLocation>,
    focus_handle: FocusHandle,
    project_list_scroll_handle: ScrollHandle,
    trusted: Option<bool>,
    focused_action: TrustDialogFocus,
    opened_at: Instant,
    trust_path_input: Entity<InputField>,
}

impl TrustDialog {
    pub fn new(
        worktree_store: WeakEntity<WorktreeStore>,
        remote_host: Option<impl Into<RemoteHostLocation>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let trust_path_input = cx.new(|cx| {
            InputField::new(window, cx, &ui_text::text!("Folder to trust"))
                .start_icon(IconName::Folder)
        });
        let mut this = Self {
            worktree_store,
            remote_host: remote_host.map(Into::into),
            restricted_paths: HashMap::default(),
            focus_handle: cx.focus_handle(),
            project_list_scroll_handle: ScrollHandle::new(),
            trust_parents: false,
            home_dir: std::env::home_dir(),
            trusted: None,
            focused_action: TrustDialogFocus::StayRestricted,
            opened_at: cx.background_executor().now(),
            trust_path_input,
        };
        this.refresh_restricted_paths(cx);

        if let Some(project) = this.single_trustable_path() {
            let default_scope = project.parent().unwrap_or(&project).to_path_buf();
            let shortened = this
                .shorten_path(&default_scope)
                .to_string_lossy()
                .into_owned();
            this.trust_path_input.update(cx, |field, cx| {
                field.set_text(&shortened, window, cx);
            });
        }
        let editor = this.trust_path_input.read(cx).editor().clone();
        editor.set_read_only(!this.trust_parents, cx);

        this
    }

    pub fn focused_action(&self) -> TrustDialogFocus {
        self.focused_action
    }

    pub fn set_focused_action(&mut self, focus: TrustDialogFocus, cx: &mut Context<Self>) {
        self.focused_action = focus;
        cx.notify();
    }

    pub fn set_trust_parents(&mut self, trust_parents: bool, cx: &mut Context<Self>) {
        self.trust_parents = trust_parents;
        let editor = self.trust_path_input.read(cx).editor().clone();
        editor.set_read_only(!trust_parents, cx);
        if !trust_parents {
            self.trust_path_input
                .update(cx, |input, cx| input.set_error(None::<SharedString>, cx));
        }
        cx.notify();
    }

    pub fn trusted_outcome(&self) -> Option<bool> {
        self.trusted
    }

    pub fn git_origins(&self) -> Vec<String> {
        self.restricted_paths
            .values()
            .filter_map(|entry| entry.git_origin.clone())
            .collect()
    }

    pub fn stay_in_restricted_mode(&mut self, cx: &mut Context<Self>) {
        self.trusted = Some(false);
        self.dismiss(cx);
    }

    pub fn trust_and_dismiss(&mut self, cx: &mut Context<Self>) {
        let scope_override = match self.edited_trust_scope(cx) {
            Ok(scope) => scope,
            Err(error) => {
                self.trust_path_input
                    .update(cx, |input, cx| input.set_error(Some(error), cx));
                return;
            }
        };

        if let Some((trusted_worktrees, worktree_store)) =
            TrustedWorktrees::try_get_global(cx).zip(self.worktree_store.upgrade())
        {
            trusted_worktrees.update(cx, |trusted_worktrees, cx| {
                let mut paths_to_trust = self
                    .restricted_paths
                    .keys()
                    .copied()
                    .map(PathTrust::Worktree)
                    .collect::<HashSet<_>>();
                if self.trust_parents {
                    if let Some(scope) = scope_override {
                        paths_to_trust.insert(PathTrust::AbsPath(scope));
                    } else {
                        paths_to_trust.extend(self.restricted_paths.values().filter_map(
                            |restricted_path| {
                                if restricted_path.is_file {
                                    None
                                } else {
                                    let parent_abs_path =
                                        restricted_path.abs_path.parent()?.to_owned();
                                    Some(PathTrust::AbsPath(parent_abs_path))
                                }
                            },
                        ));
                    }
                }
                trusted_worktrees.trust(&worktree_store, paths_to_trust, cx);
            });
        }

        self.trusted = Some(true);
        self.dismiss(cx);
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub fn refresh_restricted_paths(&mut self, cx: &mut Context<Self>) {
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            if let Some(worktree_store) = self.worktree_store.upgrade() {
                let new_restricted_worktrees = trusted_worktrees
                    .read(cx)
                    .restricted_worktrees(&worktree_store, cx)
                    .into_iter()
                    .filter_map(|(worktree_id, abs_path)| {
                        let worktree = worktree_store.read(cx).worktree_for_id(worktree_id, cx)?;
                        let is_file = worktree.read(cx).is_single_file();
                        let git_origin = if self.remote_host.is_none() && !is_file {
                            read_git_remote_origin(&abs_path)
                        } else {
                            None
                        };
                        Some((
                            worktree_id,
                            RestrictedPath {
                                abs_path,
                                is_file,
                                host: self.remote_host.clone(),
                                git_origin,
                            },
                        ))
                    })
                    .collect::<HashMap<_, _>>();

                if self.restricted_paths != new_restricted_worktrees {
                    self.trust_parents = false;
                    self.restricted_paths = new_restricted_worktrees;
                    if self.restricted_paths.is_empty() {
                        self.trusted = Some(true);
                        self.dismiss(cx);
                    } else {
                        cx.notify();
                    }
                }
            }
        } else if !self.restricted_paths.is_empty() {
            self.restricted_paths.clear();
            cx.notify();
        }
    }

    fn build_trust_label(&self) -> Option<SharedString> {
        let mut has_restricted_files = false;
        let available_parents = self
            .restricted_paths
            .values()
            .filter(|restricted_path| {
                has_restricted_files |= restricted_path.is_file;
                !restricted_path.is_file
            })
            .filter_map(|restricted_path| restricted_path.abs_path.parent())
            .collect::<SmallVec<[_; 2]>>();
        match available_parents.len() {
            0 => {
                if has_restricted_files {
                    Some(ui_text::text!("Trust all single files"))
                } else {
                    None
                }
            }
            1 => Some(ui_text::text!(
                "Trust all folders in {folder}",
                folder = self.shorten_path(available_parents[0]).display()
            )),
            _ => Some(ui_text::text!("Trust all projects in the parent folders")),
        }
    }

    fn shorten_path<'a>(&self, path: &'a Path) -> Cow<'a, Path> {
        match &self.home_dir {
            Some(home_dir) => path
                .strip_prefix(home_dir)
                .map(|stripped| Path::new("~").join(stripped))
                .map(Cow::Owned)
                .unwrap_or(Cow::Borrowed(path)),
            None => Cow::Borrowed(path),
        }
    }

    fn edited_trust_scope(&self, cx: &App) -> Result<Option<PathBuf>, SharedString> {
        if !self.trust_parents {
            return Ok(None);
        }
        let Some(project) = self.single_trustable_path() else {
            return Ok(None);
        };
        let typed = self.trust_path_input.read(cx).text(cx);
        let path_style = self
            .worktree_store
            .upgrade()
            .map(|store| store.read(cx).path_style())
            .unwrap_or_else(PathStyle::local);
        validate_trust_scope(&typed, &project, self.home_dir.as_deref(), path_style).map(Some)
    }

    fn single_trustable_path(&self) -> Option<Arc<Path>> {
        let mut projects = self
            .restricted_paths
            .values()
            .filter(|restricted_path| !restricted_path.is_file)
            .map(|restricted_path| restricted_path.abs_path.clone());
        let only = projects.next()?;
        projects.next().is_none().then_some(only)
    }
}

impl Focusable for TrustDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for TrustDialog {}

impl ModalView for TrustDialog {
    fn render_bare(&self) -> bool {
        true
    }

    fn fade_out_background(&self) -> bool {
        true
    }

    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> DismissDecision {
        match self.trusted {
            Some(_) => DismissDecision::Dismiss(true),
            None => DismissDecision::Dismiss(false),
        }
    }
}

impl Render for TrustDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.restricted_paths.is_empty() {
            self.dismiss(cx);
            return v_flex().into_any_element();
        }

        let now = cx.background_executor().now();
        let scrim_factor = match sample_dialog_scrim_opacity(
            now.saturating_duration_since(self.opened_at),
            ModalVariant::Confirm,
            cx.reduce_motion(),
        ) {
            Some(factor) => {
                window.request_animation_frame();
                factor
            }
            None => 1.0,
        };

        let theme = cx.theme();
        let colors = theme.colors().clone();
        let moon = theme.moon().clone();
        let moon_tokens = theme.moon_tokens().clone();

        let restricted_count = self.restricted_paths.len();
        let title: SharedString = if restricted_count == 1 {
            ui_text::text!("Do you trust the authors of this folder?")
        } else {
            ui_text::text!(
                "Do you trust the authors of these {count} folders?",
                count = restricted_count
            )
        };

        let trust_label = self.build_trust_label();
        let trust_input = self
            .single_trustable_path()
            .is_some()
            .then(|| self.trust_path_input.clone());
        let blocked_items = trust_dialog_blocked_items();

        let path_rows: Vec<_> = self
            .restricted_paths
            .values()
            .filter_map(|restricted_path| {
                let abs_path = if restricted_path.is_file {
                    restricted_path.abs_path.parent()
                } else {
                    Some(restricted_path.abs_path.as_ref())
                }?;
                let label = match &restricted_path.host {
                    Some(remote_host) => match &remote_host.user_name {
                        Some(user_name) => format!(
                            "{} ({}@{})",
                            self.shorten_path(abs_path).display(),
                            user_name,
                            remote_host.host_identifier
                        ),
                        None => format!(
                            "{} ({})",
                            self.shorten_path(abs_path).display(),
                            remote_host.host_identifier
                        ),
                    },
                    None => self.shorten_path(abs_path).display().to_string(),
                };
                let origin = restricted_path.git_origin.clone();
                Some(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    Icon::new(IconName::Folder)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(label)
                                        .buffer_font(cx)
                                        .size(LabelSize::Small)
                                        .color(Color::Default)
                                        .truncate_middle(),
                                ),
                        )
                        .when_some(origin, |this, origin_url| {
                            this.child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .pl(px(18.0))
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        Label::new(ui_text::text!("Origin:"))
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                    .child(
                                        Label::new(origin_url)
                                            .buffer_font(cx)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted)
                                            .truncate_middle(),
                                    ),
                            )
                        }),
                )
            })
            .collect();

        let dialog = MoonDialog::new("moon-trust-dialog", title)
            .variant(ModalVariant::Confirm)
            .size(ModalSize::Medium)
            .show_dismiss(false)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(12.0))
                    // Folder path(s) & Git remote origin
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(moon.surface_sunken)
                            .border(moon_tokens.border_width)
                            .border_color(colors.border_variant)
                            .vertical_scrollbar_for(&self.project_list_scroll_handle, window, cx)
                            .child(
                                v_flex()
                                    .id("trust-dialog-paths")
                                    .max_h_24()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.project_list_scroll_handle)
                                    .gap(px(6.0))
                                    .children(path_rows),
                            ),
                    )
                    // Capabilities enabled when trusting (UC-10 / 04 C.13.3)
                    .child(
                        v_flex()
                            .w_full()
                            .p(px(12.0))
                            .gap(px(8.0))
                            .rounded(px(8.0))
                            .bg(moon.surface_sunken)
                            .border(moon_tokens.border_width)
                            .border_color(colors.border_variant)
                            .child(
                                Label::new(ui_text::text!(
                                    "Trusted folders can run code automatically:"
                                ))
                                .size(LabelSize::Small)
                                .weight(FontWeight::SEMIBOLD)
                                .color(Color::Default),
                            )
                            .child(
                                v_flex()
                                    .gap(px(5.0))
                                    .children(blocked_items.into_iter().map(|text| {
                                        h_flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .size(px(4.0))
                                                    .rounded_full()
                                                    .bg(colors.text_muted),
                                            )
                                            .child(
                                                Label::new(text)
                                                    .size(LabelSize::Small)
                                                    .color(Color::Muted),
                                            )
                                    })),
                            ),
                    )
                    .child(
                        Label::new(ui_text::text!(
                            "In Restricted mode you can still browse and edit safely."
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    // Parent folder trust option
                    .when_some(trust_label, |this, trust_label| {
                        let trust_card = v_flex()
                            .w_full()
                            .p(px(10.0))
                            .gap(px(8.0))
                            .rounded(px(8.0))
                            .border(moon_tokens.border_width)
                            .border_color(if self.trust_parents {
                                moon.accent_human
                            } else {
                                colors.border_variant
                            })
                            .bg(moon.surface_sunken);

                        match trust_input {
                            Some(input) => this.child(
                                trust_card
                                    .child(
                                        Checkbox::new(
                                            "trust-parents",
                                            ToggleState::from(self.trust_parents),
                                        )
                                        .label(trust_label)
                                        .on_click(
                                            cx.listener(|this, state: &ToggleState, _, cx| {
                                                this.set_trust_parents(state.selected(), cx);
                                                cx.stop_propagation();
                                            }),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .when(!self.trust_parents, |el| el.opacity(0.65))
                                            .child(input),
                                    ),
                            ),
                            None => this.child(
                                trust_card.child(
                                    Checkbox::new(
                                        "trust-parents",
                                        ToggleState::from(self.trust_parents),
                                    )
                                    .label(trust_label)
                                    .on_click(cx.listener(
                                        |this, state: &ToggleState, _, cx| {
                                            this.set_trust_parents(state.selected(), cx);
                                            cx.stop_propagation();
                                        },
                                    )),
                                ),
                            ),
                        }
                    }),
            )
            .footer_action(
                Button::new(
                    "trust-dialog-restricted",
                    ui_text::text!("Stay in Restricted mode"),
                )
                .style(ButtonStyle::Secondary)
                .size(ButtonSize::Medium)
                .toggle_state(self.focused_action == TrustDialogFocus::StayRestricted)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.stay_in_restricted_mode(cx);
                    cx.stop_propagation();
                })),
            )
            .footer_action(
                Button::new("trust-dialog-trust", ui_text::text!("Trust folder"))
                    .style(ButtonStyle::PrimaryHuman)
                    .size(ButtonSize::Medium)
                    .toggle_state(self.focused_action == TrustDialogFocus::TrustFolder)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.trust_and_dismiss(cx);
                        cx.stop_propagation();
                    })),
            );

        let scrim = ModalVariant::Confirm.scrim_color(cx).opacity(scrim_factor);

        v_flex()
            .id("trust-dialog-scrim")
            .occlude()
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .bg(scrim)
            .key_context("SecurityModal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::Cancel, _window, cx| {
                this.stay_in_restricted_mode(cx);
            }))
            .on_action(
                cx.listener(|this, _: &ToggleWorktreeSecurity, _window, cx| {
                    this.stay_in_restricted_mode(cx);
                }),
            )
            .on_action(cx.listener(|this, _: &menu::Confirm, _window, cx| {
                // Safe default (04 C.13.3): Enter triggers whichever button has focus,
                // starting on "Stay in Restricted mode".
                match this.focused_action {
                    TrustDialogFocus::StayRestricted => this.stay_in_restricted_mode(cx),
                    TrustDialogFocus::TrustFolder => this.trust_and_dismiss(cx),
                }
            }))
            .on_key_down(
                cx.listener(|this, event: &gpui::KeyDownEvent, _window, cx| {
                    if event.keystroke.modifiers.modified() {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "tab" | "right" | "left" => {
                            this.focused_action =
                                if this.focused_action == TrustDialogFocus::StayRestricted {
                                    TrustDialogFocus::TrustFolder
                                } else {
                                    TrustDialogFocus::StayRestricted
                                };
                            cx.notify();
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                }),
            )
            .child(
                div()
                    .opacity(scrim_factor)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(dialog),
            )
            .into_any_element()
    }
}

/// Validates a user-edited trust-scope path. Returns the absolute folder to trust when `typed`
/// is an ancestor of (or equal to) `project`; otherwise an error message for display.
pub fn validate_trust_scope(
    typed: &str,
    project: &Path,
    home_dir: Option<&Path>,
    path_style: PathStyle,
) -> Result<PathBuf, SharedString> {
    let trimmed = typed.trim();
    if trimmed.is_empty() {
        return Err(ui_text::text!("Enter a folder to trust"));
    }
    let expanded = match (trimmed.strip_prefix('~'), home_dir) {
        (Some(rest), Some(home_dir)) => home_dir.join(
            rest.strip_prefix(path_style.primary_separator())
                .unwrap_or(rest),
        ),
        _ => PathBuf::from(trimmed),
    };
    if !util::paths::is_absolute(&expanded.to_string_lossy(), path_style) {
        return Err(ui_text::text!("Enter an absolute folder path"));
    }
    if !project.starts_with(&expanded) {
        return Err(ui_text::text!("Must be a parent folder of the project"));
    }
    Ok(expanded)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use fs::FakeFs;
    use gpui::{PromptButton, PromptLevel, TestAppContext};
    use project::{Project, trusted_worktrees::TrustedWorktrees};
    use serde_json::json;
    use util::path;

    use super::*;
    use crate::{Workspace, tests::init_test};

    struct TestErasedEditor {
        text: std::sync::Mutex<String>,
        focus_handle: FocusHandle,
    }

    impl ui_input::ErasedEditor for TestErasedEditor {
        fn text(&self, _cx: &App) -> String {
            self.text
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_default()
        }
        fn set_text(&self, text: &str, _window: &mut Window, _cx: &mut App) {
            if let Ok(mut guard) = self.text.lock() {
                *guard = text.to_string();
            }
        }
        fn clear(&self, _window: &mut Window, _cx: &mut App) {
            if let Ok(mut guard) = self.text.lock() {
                guard.clear();
            }
        }
        fn set_placeholder_text(&self, _text: &str, _window: &mut Window, _: &mut App) {}
        fn move_selection_to_end(&self, _window: &mut Window, _: &mut App) {}
        fn select_all(&self, _window: &mut Window, _cx: &mut App) {}
        fn set_masked(&self, _masked: bool, _window: &mut Window, _cx: &mut App) {}
        fn set_read_only(&self, _read_only: bool, _cx: &mut App) {}
        fn set_multiline(&self, _max_lines: Option<usize>, _window: &mut Window, _cx: &mut App) {}
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
        fn subscribe(
            &self,
            _callback: Box<dyn FnMut(ui_input::ErasedEditorEvent, &mut Window, &mut App) + 'static>,
            _window: &mut Window,
            _cx: &mut App,
        ) -> gpui::Subscription {
            gpui::Subscription::new(|| {})
        }
        fn render(&self, _window: &mut Window, _cx: &App) -> gpui::AnyElement {
            div().into_any_element()
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn ensure_test_editor_factory() {
        let _ = ui_input::ERASED_EDITOR_FACTORY.set(|_window, cx| {
            Arc::new(TestErasedEditor {
                text: std::sync::Mutex::new(String::new()),
                focus_handle: cx.focus_handle(),
            })
        });
    }

    #[test]
    fn prompt_plan_maps_eclipse_unsaved_and_standard_confirm_per_07() {
        // Unsaved tab close: standard Confirm (never Eclipse), Save default (0), Don't save left (1, Danger).
        let unsaved = plan_prompt_buttons(
            PromptLevel::Warning,
            None,
            &[
                PromptButton::new("Save"),
                PromptButton::new("Don't Save"),
                PromptButton::cancel("Cancel"),
            ],
        );
        assert_eq!(unsaved.variant, ModalVariant::Confirm);
        assert_eq!(unsaved.size, ModalSize::Small);
        assert_eq!(unsaved.default_action_index, 0);
        assert_eq!(unsaved.left_slot_index, Some(1));
        assert_eq!(unsaved.secondary_confirm_index, Some(1));
        assert_eq!(unsaved.cancel_action_index, Some(2));
        assert_eq!(
            unsaved.button_styles,
            vec![
                ButtonStyle::PrimaryHuman,
                ButtonStyle::Danger,
                ButtonStyle::Secondary,
            ]
        );

        // Critical / destructive: EclipseConfirm, DangerSolid, default focus MUST be Cancel.
        let destructive = plan_prompt_buttons(
            PromptLevel::Critical,
            Some("12 files will return to their last commit."),
            &[
                PromptButton::new("Discard 12 files"),
                PromptButton::cancel("Cancel"),
            ],
        );
        assert_eq!(destructive.variant, ModalVariant::EclipseConfirm);
        assert_eq!(destructive.default_action_index, 1);
        assert_eq!(destructive.secondary_confirm_index, Some(0));
        assert_eq!(destructive.cancel_action_index, Some(1));
        assert_eq!(
            destructive.button_styles,
            vec![ButtonStyle::DangerSolid, ButtonStyle::Secondary]
        );
    }

    #[test]
    fn scrim_motion_respects_eclipse_400ms_confirm_240ms_and_reduce_motion_120ms() {
        assert!(
            sample_dialog_scrim_opacity(
                Duration::from_millis(200),
                ModalVariant::EclipseConfirm,
                false
            )
            .is_some()
        );
        assert!(
            sample_dialog_scrim_opacity(
                Duration::from_millis(400),
                ModalVariant::EclipseConfirm,
                false
            )
            .is_none()
        );
        assert!(
            sample_dialog_scrim_opacity(Duration::from_millis(240), ModalVariant::Confirm, false)
                .is_none()
        );
        assert!(
            sample_dialog_scrim_opacity(
                Duration::from_millis(60),
                ModalVariant::EclipseConfirm,
                true
            )
            .is_some()
        );
        assert!(
            sample_dialog_scrim_opacity(
                Duration::from_millis(120),
                ModalVariant::EclipseConfirm,
                true
            )
            .is_none()
        );
    }

    #[test]
    fn parse_and_read_git_origin_handles_repo_and_worktree() {
        let config = r#"
[core]
    repositoryformatversion = 0
[remote "origin"]
    url = git@github.com:handonn2000/moon.git
    fetch = +refs/heads/*:refs/remotes/origin/*
"#;
        assert_eq!(
            parse_git_origin_url(config).as_deref(),
            Some("git@github.com:handonn2000/moon.git")
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std_fs::create_dir_all(repo.join(".git")).unwrap();
        std_fs::write(repo.join(".git/config"), config).unwrap();
        assert_eq!(
            read_git_remote_origin(&repo).as_deref(),
            Some("git@github.com:handonn2000/moon.git")
        );

        // Linked worktree with `.git` file + `commondir`
        let worktree = dir.path().join("wt");
        let wt_gitdir = repo.join(".git/worktrees/wt");
        std_fs::create_dir_all(&worktree).unwrap();
        std_fs::create_dir_all(&wt_gitdir).unwrap();
        std_fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();
        std_fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
        assert_eq!(
            read_git_remote_origin(&worktree).as_deref(),
            Some("git@github.com:handonn2000/moon.git")
        );
    }

    #[cfg(unix)]
    #[test]
    fn trust_scope_validation_matches_ancestor_and_tilde_rules() {
        let project = Path::new("/Users/me/dev/moon/wt/g24");
        let home = Path::new("/Users/me");
        assert_eq!(
            validate_trust_scope("/Users/me/dev/moon", project, Some(home), PathStyle::Unix)
                .unwrap(),
            PathBuf::from("/Users/me/dev/moon")
        );
        assert_eq!(
            validate_trust_scope("~/dev/moon", project, Some(home), PathStyle::Unix).unwrap(),
            PathBuf::from("/Users/me/dev/moon")
        );
        assert!(
            validate_trust_scope("/Users/other", project, Some(home), PathStyle::Unix).is_err()
        );
        assert!(validate_trust_scope("relative", project, Some(home), PathStyle::Unix).is_err());
        assert!(validate_trust_scope("  ", project, Some(home), PathStyle::Unix).is_err());
    }

    #[gpui::test]
    async fn eclipse_dialog_defaults_focus_to_cancel_and_gates_confirmation_text(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        ensure_test_editor_factory();
        let confirmed = Rc::new(Cell::new(false));
        let cancelled = Rc::new(Cell::new(false));

        let (dialog, window_cx) = cx.add_window_view({
            let confirmed = confirmed.clone();
            let cancelled = cancelled.clone();
            move |window, cx| {
                EclipseDialog::new(
                    "Discard all changes in 24 files?",
                    "Discard 24 files",
                    move |_, _| confirmed.set(true),
                    cx,
                )
                .body("24 files will return to their last commit. This can't be undone.")
                .require_confirmation_text("discard", window, cx)
                .on_cancel(move |_, _| cancelled.set(true))
            }
        });

        dialog.read_with(window_cx, |dialog, cx| {
            assert_eq!(dialog.focused_action(), DialogFocus::Cancel);
            assert!(!dialog.can_confirm(cx));
        });

        // Cannot confirm until typed text matches "discard".
        dialog.update_in(window_cx, |dialog, window, cx| {
            dialog.trigger_confirm(window, cx);
        });
        assert!(!confirmed.get());

        dialog.update_in(window_cx, |dialog, window, cx| {
            dialog.set_confirmation_input_text("discard", window, cx);
            assert!(dialog.can_confirm(cx));
            dialog.trigger_confirm(window, cx);
        });
        assert!(confirmed.get());
        assert!(!cancelled.get());
    }

    #[gpui::test]
    async fn unsaved_confirm_dialog_supports_save_dont_save_and_cancel(cx: &mut TestAppContext) {
        init_test(cx);
        let saved = Rc::new(Cell::new(false));
        let discarded = Rc::new(Cell::new(false));
        let cancelled = Rc::new(Cell::new(false));

        let (dialog, window_cx) = cx.add_window_view({
            let saved = saved.clone();
            let discarded = discarded.clone();
            let cancelled = cancelled.clone();
            move |_, cx| {
                ConfirmDialog::unsaved_changes(
                    "client.rs",
                    move |_, _| saved.set(true),
                    move |_, _| discarded.set(true),
                    move |_, _| cancelled.set(true),
                    cx,
                )
            }
        });

        dialog.read_with(window_cx, |dialog, _| {
            assert_eq!(dialog.focused_action(), DialogFocus::Primary);
            assert_eq!(dialog.title.as_ref(), "Save changes to client.rs?");
        });

        dialog.update_in(window_cx, |dialog, window, cx| {
            dialog.trigger_secondary_danger(window, cx);
        });
        assert!(discarded.get());
        assert!(!saved.get());
        assert!(!cancelled.get());
    }

    #[gpui::test]
    async fn trust_dialog_defaults_safe_lists_agent_restrictions_and_trusts_worktree(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        ensure_test_editor_factory();
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/untrusted"), json!({ "README.md": "# hello\n" }))
            .await;
        let project = Project::test(fs, [path!("/untrusted").as_ref()], cx).await;
        let worktree_store = project.read_with(cx, |project, _| project.worktree_store());

        cx.update(|cx| {
            project::trusted_worktrees::init(Default::default(), cx);
            project::trusted_worktrees::track_worktree_trust(
                worktree_store.clone(),
                None,
                None,
                None,
                cx,
            );
            let worktree_ids: HashSet<PathTrust> = worktree_store
                .read(cx)
                .worktrees()
                .map(|wt| PathTrust::Worktree(wt.read(cx).id()))
                .collect();
            let trusted = TrustedWorktrees::try_get_global(cx).expect("trusted store");
            trusted.update(cx, |trusted, cx| {
                trusted.restrict(worktree_store.downgrade(), worktree_ids, cx);
            });
            assert!(TrustedWorktrees::has_restricted_worktrees(
                &worktree_store,
                cx
            ));
        });

        let (workspace, window_cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        workspace.update_in(window_cx, |workspace, window, cx| {
            workspace.show_worktree_trust_security_modal(false, window, cx);
        });

        let trust_modal = workspace
            .read_with(window_cx, |workspace, cx| {
                workspace.active_modal::<TrustDialog>(cx)
            })
            .expect("trust dialog should open for restricted worktree");

        // Safe default focus is Stay in Restricted mode, and blocked list mentions agents + rule files.
        trust_modal.read_with(window_cx, |dialog, _| {
            assert_eq!(dialog.focused_action(), TrustDialogFocus::StayRestricted);
        });
        let blocked = trust_dialog_blocked_items();
        assert!(blocked.iter().any(|item| item.contains("Agents")));
        assert!(blocked.iter().any(|item| item.contains("CLAUDE.md")));

        // Trusting worktree clears restricted state and AC-10.2: reopening does not show modal again.
        trust_modal.update(window_cx, |dialog, cx| {
            dialog.trust_and_dismiss(cx);
            assert_eq!(dialog.trusted_outcome(), Some(true));
        });
        window_cx.update(|_, cx| {
            assert!(!TrustedWorktrees::has_restricted_worktrees(
                &worktree_store,
                cx
            ));
        });

        workspace.update_in(window_cx, |workspace, window, cx| {
            workspace.show_worktree_trust_security_modal(false, window, cx);
            assert!(workspace.active_modal::<TrustDialog>(cx).is_none());
        });
    }

    #[gpui::test]
    async fn moon_prompt_dialog_replaces_nsalert_with_eclipse_and_confirm_keyboard_semantics(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let responses = Rc::new(std::cell::RefCell::new(Vec::<usize>::new()));

        let (eclipse_prompt, window_cx) = cx.add_window_view(|_, cx| {
            MoonPromptDialog::new(
                PromptLevel::Critical,
                "Discard all changes in 4 files?",
                Some("This can't be undone."),
                &[
                    PromptButton::new("Discard 4 files"),
                    PromptButton::cancel("Cancel"),
                ],
                cx,
            )
        });
        window_cx.update(|_, cx| {
            let responses = responses.clone();
            cx.subscribe(&eclipse_prompt, move |_, event: &PromptResponse, _| {
                responses.borrow_mut().push(event.0);
            })
            .detach();
        });

        eclipse_prompt.read_with(window_cx, |prompt, _| {
            assert_eq!(prompt.variant(), ModalVariant::EclipseConfirm);
            assert_eq!(prompt.key_context_name(), "EclipseDialog");
            // Default focus MUST be Cancel (index 1) so Enter cancels instead of destroying.
            assert_eq!(prompt.active_action_index(), 1);
        });

        eclipse_prompt.update_in(window_cx, |prompt, window, cx| {
            prompt.confirm(&menu::Confirm, window, cx);
            prompt.secondary_confirm(&menu::SecondaryConfirm, window, cx);
            prompt.cancel(&menu::Cancel, window, cx);
        });
        assert_eq!(*responses.borrow(), vec![1, 0, 1]);
    }
}
