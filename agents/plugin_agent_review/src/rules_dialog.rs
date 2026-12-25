use std::path::PathBuf;

use agent_changes::{DecidedChange, RuleDraft, RuleId, RuleKind, RuleReplay};
use anyhow::Result;
use editor::{Editor, EditorEvent};
use gpui::{
    AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Role,
    SharedString, Subscription, Task, Window, px,
};
use ui::{Button, ButtonSize, ButtonStyle, Kbd, ModalSize, MoonDialog, prelude::*};
use ui_text::text;
use util::ResultExt as _;
use workspace::ModalView;

use crate::{
    checks_dialog::{error_line, field, hint, scrim, text_input},
    verifier::{Verifier, verifier},
};

/// Examples of each kind that a replay lists.
const EXAMPLES: usize = 3;

/// Where a person writes a rule, and sees what it would have said about changes they already
/// decided on before keeping it.
pub(crate) struct RulesDialog {
    root: PathBuf,
    kind: RuleKind,
    pattern: Entity<Editor>,
    message: Entity<Editor>,
    ignored: Entity<Editor>,
    history: Option<Result<Vec<DecidedChange>, SharedString>>,
    saving: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl RulesDialog {
    pub(crate) fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pattern = text_input(text!(r"For example \.unwrap\(\)"), "", window, cx);
        let message = text_input(text!("What to do instead"), "", window, cx);
        let ignored = text_input(text!("For example tests, *.md"), "", window, cx);
        let mut subscriptions: Vec<_> = [&pattern, &ignored]
            .into_iter()
            .map(|editor| {
                cx.subscribe(editor, |_, _, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        cx.notify();
                    }
                })
            })
            .collect();
        if let Some(verifier) = verifier(cx) {
            subscriptions.push(cx.observe(&verifier, |_, _, cx| cx.notify()));
            let history = verifier.read(cx).decided_changes(&root, cx);
            cx.spawn(async move |dialog, cx| {
                let history = history
                    .await
                    .map_err(|error| SharedString::from(format!("{error:#}")));
                dialog
                    .update(cx, |dialog, cx| {
                        dialog.history = Some(history);
                        cx.notify();
                    })
                    .log_err();
            })
            .detach();
        }
        Self {
            root,
            kind: RuleKind::Pattern,
            pattern,
            message,
            ignored,
            history: None,
            saving: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn draft(&self, cx: &App) -> RuleDraft {
        let typed = |editor: &Entity<Editor>| editor.read(cx).text(cx).trim().to_owned();
        RuleDraft {
            kind: self.kind,
            pattern: typed(&self.pattern),
            message: typed(&self.message),
            ignored: typed(&self.ignored)
                .split(',')
                .map(|glob| glob.trim().to_owned())
                .filter(|glob| !glob.is_empty())
                .collect(),
        }
    }

    /// What the rule being written would have said, or why it can't run.
    pub(crate) fn replay(&self, cx: &App) -> Option<Result<RuleReplay, SharedString>> {
        let draft = self.draft(cx);
        if draft.pattern.is_empty() {
            return None;
        }
        let rule = match draft.compile() {
            Ok(rule) => rule,
            Err(error) => {
                return Some(Err(text!(
                    "This can't be used as it is: {error}",
                    error = format!("{error:#}")
                )));
            }
        };
        Some(match self.history.as_ref()? {
            Ok(history) => Ok(RuleReplay::new(&rule, &self.root, history)),
            Err(error) => Err(error.clone()),
        })
    }

    fn store(
        &mut self,
        cx: &mut Context<Self>,
        store: impl FnOnce(&mut Verifier, &mut Context<Verifier>) -> Task<Result<()>>,
        stored: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
    ) {
        let Some(verifier) = verifier(cx) else {
            return;
        };
        if self.saving {
            return;
        }
        self.saving = true;
        self.error = None;
        let storing = verifier.update(cx, store);
        cx.spawn_in(window, async move |dialog, cx| {
            let result = storing.await;
            dialog
                .update_in(cx, |dialog, window, cx| {
                    dialog.saving = false;
                    match result {
                        Ok(()) => stored(dialog, window, cx),
                        Err(error) => dialog.error = Some(format!("{error:#}").into()),
                    }
                    cx.notify();
                })
                .log_err();
        })
        .detach();
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn fill_for_test(
        &mut self,
        pattern: &str,
        history: Vec<DecidedChange>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pattern
            .update(cx, |editor, cx| editor.set_text(pattern, window, cx));
        self.history = Some(Ok(history));
    }

    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.draft(cx);
        if draft.message.is_empty() {
            self.error = Some(text!("Say what the agent should do instead."));
            cx.notify();
            return;
        }
        let root = self.root.clone();
        self.store(
            cx,
            move |verifier, cx| verifier.add_rule(&root, draft, cx),
            |dialog, window, cx| {
                for editor in [&dialog.pattern, &dialog.message, &dialog.ignored] {
                    editor.update(cx, |editor, cx| editor.set_text("", window, cx));
                }
            },
            window,
        );
    }

    fn remove(&mut self, rule: RuleId, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.store(
            cx,
            move |verifier, cx| verifier.remove_rule(&root, rule, cx),
            |_, _, _| {},
            window,
        );
    }

    fn examples(&self, heading: SharedString, changes: &[DecidedChange], cx: &App) -> AnyElement {
        let colors = cx.theme().colors();
        v_flex()
            .child(hint(heading, cx))
            .children(changes.iter().rev().take(EXAMPLES).map(|change| {
                let path = change
                    .abs_path
                    .strip_prefix(&self.root)
                    .unwrap_or(&change.abs_path);
                let place = format!("{}:{}", path.display(), change.row + 1);
                h_flex()
                    .gap(px(8.0))
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .child(div().flex_none().font_buffer(cx).child(place))
                    .children(change.reason.clone().map(|reason| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.text_placeholder)
                            .child(reason)
                    }))
            }))
            .into_any_element()
    }

    fn replay_block(&self, cx: &App) -> Option<AnyElement> {
        let replay = match self.replay(cx)? {
            Ok(replay) => replay,
            Err(error) => return Some(error_line("rule-invalid", error, cx)),
        };
        if replay.rejected + replay.accepted == 0 {
            return None;
        }
        let mut block = v_flex()
            .id("rule-replay")
            .role(Role::Status)
            .gap(px(4.0))
            .child(hint(
                text!(
                    "On changes you already decided on, it would warn about {caught} of {rejected} you rejected, and {alarms} of {accepted} you accepted.",
                    caught = replay.caught.len(),
                    rejected = replay.rejected,
                    alarms = replay.false_alarms.len(),
                    accepted = replay.accepted
                ),
                cx,
            ));
        if !replay.caught.is_empty() {
            block = block.child(self.examples(text!("You rejected:"), &replay.caught, cx));
        }
        if !replay.false_alarms.is_empty() {
            block = block.child(self.examples(
                text!("You accepted, so these would be false alarms:"),
                &replay.false_alarms,
                cx,
            ));
        }
        Some(block.into_any_element())
    }

    fn kind_button(
        &self,
        id: &'static str,
        kind: RuleKind,
        label: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Button::new(id, label)
            .style(if self.kind == kind {
                ButtonStyle::Secondary
            } else {
                ButtonStyle::Subtle
            })
            .toggle_state(self.kind == kind)
            .size(ButtonSize::Small)
            .label_size(LabelSize::Small)
            .on_click(cx.listener(move |dialog, _, _, cx| {
                dialog.kind = kind;
                cx.notify();
            }))
            .into_any_element()
    }
}

impl EventEmitter<DismissEvent> for RulesDialog {}

impl Focusable for RulesDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.pattern.focus_handle(cx)
    }
}

impl ModalView for RulesDialog {
    fn render_bare(&self) -> bool {
        true
    }
}

impl Render for RulesDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rules: Vec<(RuleId, SharedString, SharedString)> = verifier(cx)
            .and_then(|verifier| {
                let checks = verifier.read(cx).checks(&self.root)?;
                Some(
                    checks
                        .rules
                        .iter()
                        .map(|active| {
                            let draft = &active.rule.draft;
                            (
                                active.rule.id,
                                draft.pattern.clone().into(),
                                draft.message.clone().into(),
                            )
                        })
                        .collect(),
                )
            })
            .unwrap_or_default();
        let rows: Vec<AnyElement> = rules
            .into_iter()
            .enumerate()
            .map(|(index, (id, pattern, message))| {
                h_flex()
                    .id(("review-rule", index))
                    .role(Role::ListItem)
                    .aria_label(format!("{pattern}, {message}"))
                    .gap(px(8.0))
                    .text_size(px(12.0))
                    .child(div().flex_none().font_buffer(cx).child(pattern))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(cx.theme().colors().text_muted)
                            .child(message),
                    )
                    .child(
                        Button::new(("remove-rule", index), text!("Remove"))
                            .style(ButtonStyle::Subtle)
                            .size(ButtonSize::Small)
                            .label_size(LabelSize::Small)
                            .disabled(self.saving)
                            .on_click(cx.listener(move |dialog, _, window, cx| {
                                dialog.remove(id, window, cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        let content = v_flex()
            .gap(px(12.0))
            .when(!rows.is_empty(), |content| {
                content.child(
                    v_flex()
                        .id("review-rules-list")
                        .role(Role::List)
                        .max_h(px(120.0))
                        .overflow_y_scroll()
                        .children(rows),
                )
            })
            .child(
                h_flex()
                    .gap(px(6.0))
                    .child(self.kind_button(
                        "rule-kind-pattern",
                        RuleKind::Pattern,
                        text!("Code that shouldn't be added"),
                        cx,
                    ))
                    .child(self.kind_button(
                        "rule-kind-fence",
                        RuleKind::Fence,
                        text!("Files to leave alone"),
                        cx,
                    )),
            )
            .child(field(
                "rule-pattern",
                match self.kind {
                    RuleKind::Pattern => text!("Regular expression for one added line"),
                    RuleKind::Fence => text!("Files or folders"),
                },
                &self.pattern,
                cx,
            ))
            .child(field("rule-message", text!("Message"), &self.message, cx))
            .child(field("rule-ignored", text!("Except in"), &self.ignored, cx))
            .children(self.replay_block(cx))
            .children(
                self.error
                    .clone()
                    .map(|error| error_line("rules-error", error, cx)),
            );
        let dialog = MoonDialog::new("rules-dialog", text!("Rules for this project"))
            .size(ModalSize::Medium)
            .show_dismiss(false)
            .body(text!(
                "A change that breaks a rule moves to the top of Review with your message. Rules only warn, and stay on this computer."
            ))
            .child(content)
            .footer_action(
                h_flex().gap(px(6.0)).child(Kbd::new("esc")).child(
                    Button::new("rules-close", text!("Close"))
                        .style(ButtonStyle::Secondary)
                        .size(ButtonSize::Medium)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                ),
            )
            .footer_action(
                Button::new("rules-add", text!("Add rule"))
                    .style(ButtonStyle::PrimaryHuman)
                    .size(ButtonSize::Medium)
                    .disabled(self.saving || !matches!(self.replay(cx), Some(Ok(_))))
                    .on_click(cx.listener(|dialog, _, window, cx| dialog.save(window, cx))),
            );
        scrim("rules-dialog-scrim", "RulesDialog", dialog, cx)
            .on_action(cx.listener(|dialog, _: &menu::Confirm, window, cx| dialog.save(window, cx)))
    }
}
