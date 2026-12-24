use std::path::PathBuf;

use agent_evidence::{CheckSettings, suggested_checks};
use anyhow::Result;
use editor::Editor;
use gpui::{
    AnyElement, App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, MouseButton, Role, SharedString, Subscription, Task, Window, px,
};
use ui::{
    Button, ButtonSize, ButtonStyle, Checkbox, Kbd, ModalSize, ModalVariant, MoonDialog,
    ToggleState, prelude::*,
};
use ui_text::text;
use util::ResultExt as _;
use workspace::ModalView;

use crate::verifier::{Verifier, verifier};

/// Where a person approves the command that checks a project, and locks tests.
pub(crate) struct ChecksDialog {
    root: PathBuf,
    command: Entity<Editor>,
    test_path: Entity<Editor>,
    after_every_turn: bool,
    suggestions: Vec<String>,
    /// Tests that the agent's changes touch.
    changed_tests: Vec<PathBuf>,
    saving: bool,
    error: Option<SharedString>,
    _verifier: Option<Subscription>,
}

/// A text field drawn like the others in Moon's dialogs.
pub(crate) fn field(
    id: &'static str,
    label: SharedString,
    input: &Entity<Editor>,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    v_flex()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(18.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text)
                .child(label),
        )
        .child(
            h_flex()
                .id(id)
                .track_focus(&input.focus_handle(cx).tab_index(0).tab_stop(true))
                .h(px(28.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(moon.border_control)
                .bg(moon.surface_sunken)
                .child(div().flex_1().min_w_0().child(input.clone())),
        )
        .into_any_element()
}

pub(crate) fn hint(text: SharedString, cx: &App) -> AnyElement {
    div()
        .text_size(px(12.0))
        .line_height(px(18.0))
        .text_color(cx.theme().colors().text_muted)
        .child(text)
        .into_any_element()
}

pub(crate) fn error_line(id: &'static str, error: SharedString, cx: &App) -> AnyElement {
    div()
        .id(id)
        .role(Role::Alert)
        .aria_label(error.clone())
        .text_size(px(12.0))
        .line_height(px(18.0))
        .text_color(cx.theme().status().error)
        .child(error)
        .into_any_element()
}

/// Dims the window behind a dialog and closes it on a click outside.
pub(crate) fn scrim<T: EventEmitter<DismissEvent> + 'static>(
    id: &'static str,
    key_context: &'static str,
    dialog: MoonDialog,
    cx: &mut Context<T>,
) -> gpui::Stateful<gpui::Div> {
    v_flex()
        .id(id)
        .occlude()
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .bg(ModalVariant::Standard.scrim_color(cx))
        .key_context(key_context)
        .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
        .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
        .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_, _, _, cx| cx.emit(DismissEvent)),
        )
        .child(
            div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(dialog),
        )
}

pub(crate) fn text_input(
    placeholder: SharedString,
    text: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = Editor::single_line(window, cx);
        editor.set_placeholder_text(&placeholder, window, cx);
        editor.set_show_gutter(false, cx);
        editor.set_text(text, window, cx);
        editor
    })
}

impl ChecksDialog {
    pub(crate) fn new(
        root: PathBuf,
        changed_tests: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings =
            verifier(cx).and_then(|verifier| verifier.read(cx).checks(&root)?.settings.clone());
        let command = settings
            .as_ref()
            .map(|settings| settings.command.clone())
            .unwrap_or_default();
        let find = cx.background_spawn({
            let root = root.clone();
            async move { suggested_checks(&root) }
        });
        cx.spawn(async move |dialog, cx| {
            let suggestions = find.await;
            dialog
                .update(cx, |dialog, cx| {
                    dialog.suggestions = suggestions;
                    cx.notify();
                })
                .log_err();
        })
        .detach();
        Self {
            command: text_input(text!("For example cargo test"), &command, window, cx),
            test_path: text_input(text!("tests/retry.rs"), "", window, cx),
            after_every_turn: settings.is_none_or(|settings| settings.after_every_turn),
            root,
            suggestions: Vec::new(),
            changed_tests,
            saving: false,
            error: None,
            _verifier: verifier(cx).map(|verifier| cx.observe(&verifier, |_, _, cx| cx.notify())),
        }
    }

    fn store(
        &mut self,
        close: bool,
        cx: &mut Context<Self>,
        store: impl FnOnce(&mut Verifier, &mut Context<Verifier>) -> Task<Result<()>>,
    ) {
        let Some(verifier) = verifier(cx) else {
            return;
        };
        if self.saving {
            return;
        }
        self.saving = true;
        self.error = None;
        let stored = verifier.update(cx, store);
        cx.spawn(async move |dialog, cx| {
            let stored = stored.await;
            dialog
                .update(cx, |dialog, cx| {
                    dialog.saving = false;
                    match stored {
                        Ok(()) if close => cx.emit(DismissEvent),
                        Ok(()) => {}
                        Err(error) => dialog.error = Some(format!("{error:#}").into()),
                    }
                    cx.notify();
                })
                .log_err();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn save(&mut self, cx: &mut Context<Self>) {
        let command = self.command.read(cx).text(cx).trim().to_owned();
        let settings = (!command.is_empty()).then_some(CheckSettings {
            command,
            after_every_turn: self.after_every_turn,
        });
        let root = self.root.clone();
        self.store(true, cx, move |verifier, cx| {
            verifier.set_check(&root, settings, cx)
        });
    }

    fn lock(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.store(false, cx, move |verifier, cx| {
            verifier.lock_test(&root, path, cx)
        });
    }

    fn lock_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.test_path.read(cx).text(cx).trim().to_owned();
        if typed.is_empty() {
            return;
        }
        let path = PathBuf::from(typed);
        let path = path
            .strip_prefix(&self.root)
            .map(|path| path.to_path_buf())
            .unwrap_or(path);
        self.test_path
            .update(cx, |editor, cx| editor.set_text("", window, cx));
        self.lock(path, cx);
    }

    fn unlock(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.store(false, cx, move |verifier, cx| {
            verifier.unlock_test(&root, path, cx)
        });
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.test_path.focus_handle(cx).is_focused(window) {
            self.lock_typed(window, cx);
        } else {
            self.save(cx);
        }
    }

    fn test_row(
        &self,
        index: usize,
        path: PathBuf,
        locked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name: SharedString = path.display().to_string().into();
        h_flex()
            .id(("locked-test", index))
            .role(Role::ListItem)
            .aria_label(name.clone())
            .gap(px(8.0))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .font_buffer(cx)
                    .text_size(px(12.0))
                    .child(name),
            )
            .child(
                Button::new(
                    ("toggle-lock", index),
                    if locked {
                        text!("Unlock")
                    } else {
                        text!("Lock")
                    },
                )
                .style(ButtonStyle::Subtle)
                .size(ButtonSize::Small)
                .label_size(LabelSize::Small)
                .disabled(self.saving)
                .on_click(cx.listener(move |dialog, _, _, cx| {
                    if locked {
                        dialog.unlock(path.clone(), cx);
                    } else {
                        dialog.lock(path.clone(), cx);
                    }
                })),
            )
            .into_any_element()
    }
}

impl EventEmitter<DismissEvent> for ChecksDialog {}

impl Focusable for ChecksDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.command.focus_handle(cx)
    }
}

impl ModalView for ChecksDialog {
    fn render_bare(&self) -> bool {
        true
    }
}

impl Render for ChecksDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let command = self.command.read(cx).text(cx);
        let suggestions: Vec<AnyElement> = self
            .suggestions
            .iter()
            .filter(|suggestion| **suggestion != command)
            .take(4)
            .enumerate()
            .map(|(index, suggestion)| {
                let chosen = suggestion.clone();
                Button::new(("suggested-check", index), suggestion.clone())
                    .style(ButtonStyle::Secondary)
                    .size(ButtonSize::Small)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(move |dialog, _, window, cx| {
                        dialog.command.update(cx, |editor, cx| {
                            editor.set_text(chosen.as_str(), window, cx)
                        });
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let locked: Vec<PathBuf> = verifier(cx)
            .and_then(|verifier| {
                let checks = verifier.read(cx).checks(&self.root)?;
                Some(checks.locked.iter().map(|test| test.path.clone()).collect())
            })
            .unwrap_or_default();
        let offered = self
            .changed_tests
            .iter()
            .filter(|path| !locked.contains(path))
            .cloned();
        let rows: Vec<AnyElement> = locked
            .iter()
            .cloned()
            .map(|path| (path, true))
            .chain(offered.map(|path| (path, false)))
            .enumerate()
            .map(|(index, (path, locked))| self.test_row(index, path, locked, cx))
            .collect();
        let content = v_flex()
            .gap(px(12.0))
            .child(field(
                "check-command",
                text!("Command"),
                &self.command,
                cx,
            ))
            .when(!suggestions.is_empty(), |content| {
                content.child(h_flex().flex_wrap().gap(px(6.0)).children(suggestions))
            })
            .child(
                Checkbox::new(
                    "check-after-every-turn",
                    ToggleState::from(self.after_every_turn),
                )
                .label(text!("Run it after each turn that changes files"))
                .on_click(cx.listener(|dialog, state: &ToggleState, _, cx| {
                    dialog.after_every_turn = state.selected();
                    cx.notify();
                })),
            )
            .child(hint(
                text!("It runs in a sandbox, without network, on a copy of the project. The copy and what it builds take disk space, and are removed after two weeks without use."),
                cx,
            ))
            .child(
                v_flex()
                    .gap(px(4.0))
                    .child(field(
                        "lock-test-path",
                        text!("Locked tests"),
                        &self.test_path,
                        cx,
                    ))
                    .child(hint(
                        text!("Moon checks with your version of a locked test, whatever the agent does to the file, and asks you before an agent edits it. Type the path of a test file and press Enter."),
                        cx,
                    ))
                    .child(
                        v_flex()
                            .id("locked-tests")
                            .role(Role::List)
                            .max_h(px(140.0))
                            .overflow_y_scroll()
                            .children(rows),
                    ),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| error_line("checks-error", error, cx)),
            );
        let dialog = MoonDialog::new("checks-dialog", text!("Check this project"))
            .size(ModalSize::Medium)
            .show_dismiss(false)
            .body(text!(
                "Moon only runs the command you save here. A project can't choose one for you."
            ))
            .child(content)
            .footer_action(
                h_flex().gap(px(6.0)).child(Kbd::new("esc")).child(
                    Button::new("checks-cancel", text!("Cancel"))
                        .style(ButtonStyle::Secondary)
                        .size(ButtonSize::Medium)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                ),
            )
            .footer_action(
                Button::new("checks-save", text!("Save"))
                    .style(ButtonStyle::PrimaryHuman)
                    .size(ButtonSize::Medium)
                    .disabled(self.saving)
                    .on_click(cx.listener(|dialog, _, _, cx| dialog.save(cx))),
            );
        scrim("checks-dialog-scrim", "ChecksDialog", dialog, cx).on_action(
            cx.listener(|dialog, _: &menu::Confirm, window, cx| dialog.confirm(window, cx)),
        )
    }
}
