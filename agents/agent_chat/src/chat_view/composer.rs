use super::*;
use crate::{
    chat_style::{composer_surface, icon, tracked_upper},
    chats::open_agent_chat_settings,
    session::AgentUpdateStatus,
};
use agent_spi::CatalogFailureCode;
use ui::{ContextMenu, IconPosition, UsageRing};

const TEXTAREA_MAX: f32 = 260.;
const COMPOSER_INSET: f32 = 12.;
const ACTION_PRIMARY_GAP: f32 = 8.;
const MODEL_CHIP_PADDING: f32 = 6.;
/// Narrower than this, the agent mode is a menu instead of three segments.
const SEGMENTED_MODE_MIN: f32 = 480.;
/// A chat this full says so above the composer.
const CONTEXT_NOTICE: f32 = ui::USAGE_RING_DANGER_THRESHOLD;
const COMPACT_COMMAND: &str = "compact";
const TRAY_RADIUS: f32 = 16.;
pub(super) const TRAY_SIDE_INSET: f32 = 16.;
pub(super) const TRAY_COMPOSER_OVERLAP: f32 = 18.;
const QUESTION_LINE_HEIGHT: f32 = 20.;
const QUESTION_COLLAPSED_LINES: usize = 4;
const QUESTION_COLLAPSE_CHARS: usize = 160;
const QUESTION_EXPANDED_FRACTION: f32 = 0.4;
const QUESTION_EXPANDED_FALLBACK: f32 = 280.;
const QUESTION_OPTIONS_FRACTION: f32 = 0.3;

pub(super) fn tray_surface(cx: &App) -> gpui::Div {
    div()
        .rounded_t(px(TRAY_RADIUS))
        .bg(composer_surface(cx))
        .border_1()
        .border_color(cx.theme().colors().border)
        .shadow_lg()
        .px(px(4.))
        .pt(px(4.))
        .pb(px(TRAY_COMPOSER_OVERLAP))
        .flex()
        .flex_col()
}

/// Clears the composer, which the ring sits at the bottom of.
const USAGE_CARD_LIFT: f32 = 22.;

impl ChatView {
    pub(super) fn render_model_chip(&self, cx: &Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let kind = session.kind();
        let settings = session.settings();
        let selection = Selection::resolve(self.store.read(cx).models(kind), settings);
        let model_label = selection.model_label(settings, kind, cx);
        let effort = selection.reasoning.map(view::reasoning_label);
        let fast = selection.fast_on();
        let colors = cx.theme().colors();
        let session = self.session.clone();
        let store = self.store.clone();
        PopoverMenu::new(SharedString::from(format!(
            "agent-model-picker-{}",
            cx.entity_id()
        )))
        .trigger(
            Chip::new(
                "agent-model-chip",
                6.,
                h_flex()
                    .h(px(24.))
                    .max_w(px(248.))
                    .min_w_0()
                    .px(px(MODEL_CHIP_PADDING))
                    .gap(px(6.))
                    .text_size(ui(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(div().min_w_0().truncate().child(model_label))
                    .when_some(effort, |this, effort| {
                        this.child(
                            div()
                                .map(|mut suffix| {
                                    suffix.style().flex_shrink = Some(1000.);
                                    suffix
                                })
                                .min_w_0()
                                .truncate()
                                .text_color(colors.text_muted.opacity(0.7))
                                .child(effort),
                        )
                    })
                    .when(fast, |this| {
                        this.child(icon(IconName::AgentFastFilled, px(13.), accent(cx)))
                    })
                    .child(icon(IconName::AgentArrowDown, px(12.), colors.text_muted)),
            )
            .shrinkable()
            .text_colors(colors.text_muted, colors.text),
        )
        .menu(move |window, cx| {
            let session = session.clone();
            let store = store.clone();
            Some(cx.new(|cx| ModelPicker::new(session, store, window, cx)))
        })
        .with_handle(self.model_picker.clone())
        .anchor(Anchor::BottomRight)
        .attach(Anchor::TopRight)
        .offset(point(px(0.), px(-6.)))
    }

    fn render_send_controls(&self, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let session = self.session.read(cx);
        let is_working = session.is_working();
        let text = self.composer.read(cx).text(cx);
        let has_content = self.composer_has_content(cx);
        let can_send = has_content
            && !self.composer_is_composing(cx)
            && (session.provider_registered(cx)
                || self.editing_queued.is_some()
                || (self.attachments.is_empty()
                    && self.attached_contexts.is_empty()
                    && app_command_for_text(&text, &self.command_items(cx)).is_some()));
        let focus_handle = self.composer.focus_handle(cx);
        let plate = page(cx);
        let stop = is_working.then(|| {
            let focus_handle = focus_handle.clone();
            div()
                .id("agent-stop")
                .size(px(scene::SEND_BUTTON_SIZE))
                .flex_none()
                .rounded_full()
                .bg(colors.text)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|style| style.opacity(0.85))
                .tooltip(move |_, cx| {
                    Tooltip::for_action_in(ui_text::text!("Stop"), &Stop, &focus_handle, cx)
                })
                .on_click(cx.listener(|this, _, window, cx| this.stop(&Stop, window, cx)))
                .child(div().size(px(11.)).rounded(px(3.)).bg(plate))
        });
        if !has_content && let Some(stop) = stop {
            return stop.into_any_element();
        }
        let hover_background = cx.theme().moon().accent_human_hover;
        let send = scene::send_button(can_send, cx)
            .when(can_send, |this| {
                this.cursor_pointer()
                    .hover(move |style| style.bg(hover_background))
                    .on_click(cx.listener(|this, _, window, cx| this.send(&Send, window, cx)))
            })
            .tooltip(move |_, cx| {
                Tooltip::for_action_in(
                    if is_working {
                        ui_text::text!("Queue message")
                    } else {
                        ui_text::text!("Send message")
                    },
                    &Send,
                    &focus_handle,
                    cx,
                )
            });
        h_flex()
            .gap(px(ACTION_PRIMARY_GAP))
            .children(stop)
            .child(send)
            .into_any_element()
    }

    fn render_mode(&self, cx: &Context<Self>) -> AnyElement {
        let session = self.session.clone();
        let handler: scene::ModeHandler = std::rc::Rc::new(move |mode, _window, cx| {
            session.update(cx, |session, cx| session.set_agent_mode(mode, cx));
        });
        let selected = self.session.read(cx).agent_mode();
        let segmented = self
            .root_bounds
            .get()
            .is_some_and(|bounds| bounds.size.width >= px(SEGMENTED_MODE_MIN));
        if segmented {
            return scene::mode_segment(selected, Some(handler), cx).into_any_element();
        }
        let colors = cx.theme().colors();
        PopoverMenu::new(SharedString::from(format!("agent-mode-{}", cx.entity_id())))
            .trigger(
                Chip::new("agent-mode-chip", 6., scene::mode_label_menu(selected, cx))
                    .tooltip(ui_text::text!("Agent mode"))
                    .text_colors(colors.text, colors.text),
            )
            .menu(move |window, cx| {
                let handler = handler.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    scene::AGENT_MODES.into_iter().fold(menu, |menu, mode| {
                        let handler = handler.clone();
                        menu.toggleable_entry(
                            scene::mode_label(mode),
                            mode == selected,
                            IconPosition::End,
                            None,
                            move |window, cx| handler(mode, window, cx),
                        )
                    })
                }))
            })
            .anchor(Anchor::BottomRight)
            .attach(Anchor::TopRight)
            .offset(point(px(0.), px(-6.)))
            .into_any_element()
    }

    fn insert_in_composer(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |editor, cx| editor.insert(text, window, cx));
        let focus_handle = self.composer.focus_handle(cx);
        window.focus(&focus_handle, cx);
    }

    /// The one percentage in the panel: how much of this chat's context is used.
    fn render_context_ring(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.session.read(cx);
        if session.entries().is_empty() {
            return None;
        }
        let fraction = session
            .context()
            .and_then(|context| context.fraction())
            .map(|fraction| fraction as f32);
        let label = match fraction {
            Some(fraction) => ui_text::text!(
                "Context {percent}% used",
                percent = (fraction.clamp(0., 1.) * 100.).round() as u32
            ),
            None => ui_text::text!("Context and limits"),
        };
        let ring = h_flex()
            .h(px(24.))
            .min_w(px(24.))
            .px(px(4.))
            .justify_center()
            .child(
                UsageRing::new(fraction.unwrap_or(0.))
                    .id("agent-context-ring")
                    .aria_label(label.clone()),
            );
        let session = self.session.clone();
        let store = self.store.clone();
        let opens_on_accounts = self.usage_opens_on_accounts.clone();
        Some(
            div()
                .debug_selector(|| "agent-context-ring".into())
                .flex_none()
                .child(
                    PopoverMenu::new(SharedString::from(format!(
                        "agent-usage-{}",
                        cx.entity_id()
                    )))
                    .trigger(Chip::new("agent-usage-chip", 6., ring).tooltip(label))
                    .menu(move |_, cx| {
                        let session = session.clone();
                        let store = store.clone();
                        let on_accounts = opens_on_accounts.take();
                        Some(cx.new(|cx| {
                            let card = UsageCard::new(session, store, cx);
                            if on_accounts {
                                card.showing_accounts()
                            } else {
                                card
                            }
                        }))
                    })
                    .with_handle(self.usage_card.clone())
                    .anchor(Anchor::BottomRight)
                    .attach(Anchor::TopRight)
                    .offset(point(px(0.), px(-USAGE_CARD_LIFT))),
                )
                .into_any_element(),
        )
    }

    /// At most one line above the composer: a nearly full context, else a nearly used plan limit.
    pub(super) fn render_usage_notice(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.session.read(cx);
        let fraction = session
            .context()
            .and_then(|context| context.fraction())
            .map(|fraction| fraction as f32)
            .filter(|fraction| *fraction >= CONTEXT_NOTICE);
        if let Some(fraction) = fraction {
            let text = ui_text::text!(
                "Context is {percent}% full.",
                percent = (fraction.min(1.) * 100.).round() as u32
            );
            let compacts = self
                .command_items(cx)
                .iter()
                .any(|item| item.name == COMPACT_COMMAND);
            let button = if compacts {
                scene::SceneButton::new(
                    "agent-context-compact",
                    ui_text::text!("Compact"),
                    scene::SceneButtonStyle::Secondary,
                )
            } else {
                scene::SceneButton::new(
                    "agent-context-start-fresh",
                    ui_text::text!("Start fresh"),
                    scene::SceneButtonStyle::Secondary,
                )
                .tooltip(ui_text::text!(
                    "Opens a new chat that keeps what was said here, without the tool output"
                ))
            };
            let chat = cx.weak_entity();
            let button = button
                .enabled(!session.is_working())
                .on_click(Some(std::rc::Rc::new(move |window, cx| {
                    chat.update(cx, |this, cx| {
                        if compacts {
                            this.send_prompt(
                                Prompt::from(format!("/{COMPACT_COMMAND}")),
                                window,
                                cx,
                            );
                        } else {
                            this.start_fresh(window, cx);
                        }
                    })
                    .log_err();
                })));
            return Some(
                scene::composer_notice(scene::NoticeTone::Danger, text, None, button, cx)
                    .into_any_element(),
            );
        }
        let kind = session.kind();
        let store = self.store.read(cx);
        let (text, resets) = limit_notice(store.plan_usage(kind)?.usage.as_ref()?)?;
        let switches = store
            .accounts(kind)
            .is_some_and(|state| state.accounts.len() > 1);
        let handle = self.usage_card.clone();
        let opens_on_accounts = self.usage_opens_on_accounts.clone();
        let button = scene::SceneButton::new(
            "agent-limit-details",
            if switches {
                ui_text::text!("Switch account")
            } else {
                ui_text::text!("See limits")
            },
            scene::SceneButtonStyle::Secondary,
        )
        .on_click(Some(std::rc::Rc::new(move |window, cx| {
            opens_on_accounts.set(switches);
            handle.show(window, cx);
        })));
        Some(
            scene::composer_notice(scene::NoticeTone::Warning, text, resets, button, cx)
                .into_any_element(),
        )
    }

    fn start_fresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let fresh = self
            .store
            .update(cx, |store, cx| store.start_fresh_session(&session, cx));
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    crate::chats::open_chat(workspace, fresh, window, cx)
                })
                .log_err();
        });
    }

    fn render_context_chips(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.attached_contexts.is_empty() {
            return None;
        }
        let colors = cx.theme().colors();
        Some(
            h_flex()
                .w_full()
                .flex_wrap()
                .px(px(14.))
                .pt(px(12.))
                .gap(px(6.))
                .children(
                    self.attached_contexts
                        .iter()
                        .enumerate()
                        .map(|(index, snippet)| {
                            let chip_label = snippet.chip_label();
                            let full_label = snippet.full_display_label();
                            h_flex()
                                .id(("agent-context-chip", index))
                                .max_w_full()
                                .h(px(24.))
                                .px(px(8.))
                                .gap(px(5.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(colors.border_variant)
                                .bg(colors.element_background)
                                .tooltip(Tooltip::text(full_label))
                                .child(
                                    Icon::new(IconName::FileCode)
                                        .size(IconSize::XSmall)
                                        .color(Color::Accent),
                                )
                                .child(
                                    div().min_w_0().truncate().child(
                                        Label::new(chip_label)
                                            .size(LabelSize::XSmall)
                                            .weight(FontWeight::MEDIUM),
                                    ),
                                )
                                .child(
                                    div()
                                        .id(("agent-context-remove", index))
                                        .size(px(16.))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded_full()
                                        .cursor_pointer()
                                        .hover(|style| style.bg(ink(0.10, cx)))
                                        .tooltip(Tooltip::text(ui_text::text!("Remove context")))
                                        .child(icon(
                                            IconName::AgentClose,
                                            px(10.),
                                            colors.text_muted,
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.remove_context_snippet(index, cx);
                                        })),
                                )
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_add_button(&self, dictating: bool, cx: &Context<Self>) -> AnyElement {
        let hover = ink(0.10, cx);
        if dictating {
            return scene::bar_glyph("agent-attach", IconName::AgentClose, cx)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .tooltip(Tooltip::text(ui_text::text!("Cancel dictation")))
                .on_click(cx.listener(|this, _, _, cx| this.cancel_dictation(cx)))
                .into_any_element();
        }
        let chat = cx.weak_entity();
        PopoverMenu::new(SharedString::from(format!("agent-add-{}", cx.entity_id())))
            .trigger(
                Chip::new(
                    "agent-add-chip",
                    4.,
                    scene::bar_glyph("agent-attach", IconName::Plus, cx),
                )
                .hover_background(hover)
                .tooltip(ui_text::text!("Add to the message")),
            )
            .menu(move |window, cx| {
                let entry = |action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                    let chat = chat.clone();
                    move |window: &mut Window, cx: &mut App| {
                        chat.update(cx, |this, cx| action(this, window, cx))
                            .log_err();
                    }
                };
                let attach = entry(|this, window, cx| this.pick_images(window, cx));
                let mention = entry(|this, window, cx| this.insert_in_composer("@", window, cx));
                let command = entry(|this, window, cx| this.insert_in_composer("/", window, cx));
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    menu.entry(ui_text::text!("Attach images"), None, attach)
                        .entry(ui_text::text!("Mention a file"), None, mention)
                        .entry(ui_text::text!("Commands"), None, command)
                }))
            })
            .anchor(Anchor::BottomLeft)
            .attach(Anchor::TopLeft)
            .offset(point(px(0.), px(-6.)))
            .into_any_element()
    }

    pub(super) fn render_pill(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let focused = self.composer.focus_handle(cx).is_focused(window);
        let show_commands =
            self.command_menu.is_some() && focused && !self.composer_is_composing(cx);
        let mut key_context = KeyContext::default();
        key_context.add("AgentComposer");
        key_context.add("OrbitComposer");
        if AgentChatSettings::get_global(cx).send_with == AgentChatSendKey::ModifierEnter {
            key_context.add("send_with_modifier");
        }
        if show_commands {
            key_context.add("command_menu");
        }
        let dictating = self.dictation_active();
        // The microphone is not default chrome (ORB-05): it appears once dictation is in use.
        let microphone = (!matches!(self.dictation, dictation::DictationState::Idle))
            .then(|| self.render_dictation_button(cx))
            .flatten();
        let voice_track = microphone
            .is_some()
            .then(|| self.render_voice_track(cx))
            .flatten();
        let model_picker = voice_track.is_none().then(|| {
            h_flex()
                .flex_1()
                .min_w_0()
                .justify_end()
                .child(self.render_model_chip(cx))
                .into_any_element()
        });
        let leading = [Some(self.render_add_button(dictating, cx)), model_picker]
            .into_iter()
            .flatten();
        let trailing = [
            voice_track,
            microphone,
            Some(self.render_mode(cx)),
            self.render_context_ring(cx),
            Some(self.render_send_controls(cx)),
        ]
        .into_iter()
        .flatten();
        let pill = scene::composer_frame(focused, cx)
            .key_context(key_context)
            .relative()
            .capture_action(cx.listener(|this, _: &editor::actions::Paste, _, cx| {
                if this.paste_images(cx) {
                    cx.stop_propagation();
                }
            }))
            .when(show_commands, |this| {
                this.child(self.render_command_menu(cx))
            })
            .children(self.render_attachment_strip(cx))
            .children(self.render_context_chips(cx))
            .child(
                div()
                    .flex_1()
                    .px(px(COMPOSER_INSET))
                    .pt(px(10.))
                    .pb(px(4.))
                    .max_h(px(TEXTAREA_MAX))
                    .child(self.composer.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(COMPOSER_INSET))
                    .pb(px(10.))
                    .child(scene::composer_bar(leading, trailing, cx)),
            );
        v_flex()
            .w_full()
            .gap(px(8.))
            .child(pill)
            .children(self.render_dictation_status(cx))
            .into_any_element()
    }

    fn footer_label_color(cx: &App) -> Hsla {
        cx.theme().colors().text_muted.opacity(0.6)
    }

    fn footer_label_row(leading: impl IntoElement, cx: &App) -> gpui::Div {
        h_flex()
            .h(px(20.))
            .min_w_0()
            .px(px(8.))
            .gap(px(6.))
            .text_size(ui(12.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(Self::footer_label_color(cx))
            .child(leading)
    }

    pub(super) fn render_agent_update(&self, cx: &App) -> Option<AnyElement> {
        let kind = self.session.read(cx).kind();
        let status = self.store.read(cx).agent_update(kind)?.clone();
        let label_text = agent_spi::agent_registry(cx).display_name(kind);
        let color = Self::footer_label_color(cx);
        let label = |leading: AnyElement, text: SharedString| {
            Self::footer_label_row(leading, cx)
                .max_w(px(280.))
                .child(div().min_w_0().truncate().child(text))
        };
        let status_icon = |icon_name| icon(icon_name, px(12.), color).into_any_element();
        Some(match status {
            AgentUpdateStatus::Updating => label(
                agent_loader("agent-update-progress", 12.).into_any_element(),
                ui_text::text!("Updating {agent}…", agent = label_text),
            )
            .into_any_element(),
            AgentUpdateStatus::Finished(message) => {
                label(status_icon(IconName::AgentCheck), message).into_any_element()
            }
            AgentUpdateStatus::Failed { message, reason } => {
                label(status_icon(IconName::AgentDangerTriangle), message)
                    .id("agent-update-failed")
                    .tooltip(Tooltip::text(reason))
                    .into_any_element()
            }
        })
    }

    /// What is going on around the chat, above the composer. Nothing going on takes no room.
    pub(super) fn render_status_strip(&self, cx: &Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let stopped = (self.last_turn_stopped && !session.is_working() && !session.run_failed())
            .then(|| {
                ui::StatusPill::new(ui_text::text!("Stopped"))
                    .tone(ui::StatusTone::Muted)
                    .icon(IconName::Stop)
            });
        let update = self.render_agent_update(cx);
        let background = self.render_background_indicator(cx);
        let empty = stopped.is_none() && update.is_none() && background.is_none();
        h_flex()
            .min_h(px(8.))
            .when(!empty, |this| this.min_h(px(24.)).pb(px(4.)))
            .gap(px(8.))
            .children(stopped)
            .children(update)
            .child(div().flex_1())
            .children(background)
    }

    pub(super) fn render_provider_issue(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let session = self.session.read(cx);
        let kind = session.kind().clone();
        let display_name = agent_spi::agent_registry(cx).display_name(&kind);
        let (tone, title, detail, retry_label) = if !session.provider_registered(cx) {
            (
                scene::CalloutTone::Muted,
                ui_text::text!("{agent} is unavailable", agent = display_name),
                ui_text::text!(
                    "Enable or configure {agent} in Agent Settings.",
                    agent = display_name
                ),
                ui_text::text!("Check again"),
            )
        } else {
            match self.store.read(cx).model_discovery_failure(&kind)? {
                CatalogFailureCode::MissingExecutable => (
                    scene::CalloutTone::Muted,
                    scene::not_installed_title(&display_name),
                    ui_text::text!(
                        "Install {agent} CLI or verify its path in Agent Settings, then retry.",
                        agent = display_name
                    ),
                    scene::check_again_label(),
                ),
                CatalogFailureCode::AuthRequired => (
                    scene::CalloutTone::Warning,
                    scene::sign_in_title(&display_name),
                    ui_text::text!(
                        "Sign in via {agent}'s CLI in your terminal, or check Agent Settings, then retry.",
                        agent = display_name
                    ),
                    ui_text::text!("Check again"),
                ),
                CatalogFailureCode::Timeout => (
                    scene::CalloutTone::Warning,
                    ui_text::text!("{agent} did not answer in time.", agent = display_name),
                    ui_text::text!("Check your connection or CLI status and retry."),
                    ui_text::text!("Check again"),
                ),
                CatalogFailureCode::Failed => return None,
            }
        };
        let store = self.store.clone();
        Some(
            div().w_full().mb(px(8.)).child(
                scene::ProviderCallout::new("agent-provider-issue", tone, title, detail)
                    .action(scene::CalloutAction {
                        id: "open-agent-settings",
                        label: ui_text::text!("Open Agent Settings"),
                        style: scene::SceneButtonStyle::Secondary,
                        on_click: Some(std::rc::Rc::new(|window, cx| {
                            open_agent_chat_settings(window, cx);
                        })),
                    })
                    .action(scene::CalloutAction {
                        id: "retry-agent-discovery",
                        label: retry_label,
                        style: scene::SceneButtonStyle::Ghost,
                        on_click: Some(std::rc::Rc::new(move |_window, cx| {
                            store.update(cx, |store, cx| {
                                store.ensure_models(kind.clone(), cx);
                                store.refresh_plan_usage(&kind, true, cx);
                                cx.notify();
                            });
                        })),
                    }),
            ),
        )
    }

    pub(super) fn render_scroll_button(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let hover_background = colors.elevated_surface_background.blend(ink(0.08, cx));
        let hover_border = colors.border.blend(ink(0.12, cx));
        h_flex()
            .absolute()
            .bottom(px(6.))
            .left_0()
            .right(px(10.))
            .justify_center()
            .child(
                h_flex()
                    .id("agent-scroll-to-bottom")
                    .h(px(30.))
                    .pl(px(11.))
                    .pr(px(13.))
                    .gap(px(6.))
                    .rounded_full()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.elevated_surface_background)
                    .shadow_md()
                    .cursor_pointer()
                    .text_size(ui(13.))
                    .hover(move |style| style.bg(hover_background).border_color(hover_border))
                    .child(div().text_color(colors.text_muted).child("↓"))
                    .child(
                        div()
                            .text_color(colors.text)
                            .child(ui_text::text!("Scroll to bottom")),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_scroll_button = false;
                        this.list.set_follow_mode(gpui::FollowMode::Tail);
                        cx.notify();
                    })),
            )
    }

    pub(super) fn pick_option(
        &mut self,
        pending_id: SharedString,
        question_id: String,
        option: String,
        multi_select: bool,
        question_count: usize,
        cx: &mut Context<Self>,
    ) {
        let labels = self.selected_options.entry(question_id).or_default();
        if multi_select {
            if let Some(position) = labels.iter().position(|label| *label == option) {
                labels.remove(position);
            } else {
                labels.push(option);
            }
            cx.notify();
            return;
        }
        *labels = vec![option];
        cx.notify();
        self._auto_advance = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTO_ADVANCE).await;
            this.update(cx, |this, cx| {
                let page = this
                    .question_pages
                    .get(pending_id.as_ref())
                    .copied()
                    .unwrap_or(0);
                if page + 1 < question_count {
                    this.question_pages.insert(pending_id.to_string(), page + 1);
                    cx.notify();
                } else {
                    this.submit_answers(&pending_id, cx);
                }
            })
            .ok();
        });
    }

    pub(super) fn submit_answer(
        &mut self,
        _: &SubmitAnswer,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.session.read(cx).pending_questions().first() else {
            return;
        };
        let pending_id = pending.id().to_string();
        let count = pending.questions.len();
        let page_index = self
            .question_pages
            .get(&pending_id)
            .copied()
            .unwrap_or(0)
            .min(count.saturating_sub(1));
        let Some(question) = pending.questions.get(page_index) else {
            return;
        };
        if self
            .answer_editors
            .get(&question.id)
            .is_some_and(|(editor, _)| Self::editor_is_composing(editor.read(cx), cx))
            || self.answer_labels(question, cx).is_empty()
        {
            return;
        }
        self.advance_question(&pending_id, page_index, count, cx);
    }

    fn advance_question(
        &mut self,
        pending_id: &str,
        page_index: usize,
        count: usize,
        cx: &mut Context<Self>,
    ) {
        if page_index + 1 >= count {
            self.submit_answers(pending_id, cx);
        } else {
            self.question_pages
                .insert(pending_id.to_string(), page_index + 1);
            cx.notify();
        }
    }

    pub(super) fn submit_answers(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(pending) = self
            .session
            .read(cx)
            .pending_questions()
            .iter()
            .find(|pending| pending.id() == id)
        else {
            return;
        };
        let answers: Vec<UserInputAnswer> = pending
            .questions
            .iter()
            .map(|question| UserInputAnswer {
                question_id: question.id.clone(),
                labels: self.answer_labels(question, cx),
            })
            .collect();
        for answer in &answers {
            self.selected_options.remove(&answer.question_id);
        }
        self.question_pages.remove(id);
        self.session
            .update(cx, |session, cx| session.answer(id, answers, cx));
    }

    pub(super) fn render_option_row(
        &self,
        key: SharedString,
        number: usize,
        label: AnyElement,
        picked: bool,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let colors = cx.theme().colors();
        let hover = ink(0.06, cx);
        h_flex()
            .id(ElementId::Name(key))
            .px(px(14.))
            .py(px(10.))
            .gap(px(12.))
            .rounded(px(12.))
            .border_1()
            .border_color(if picked {
                ink(0.16, cx)
            } else {
                gpui::transparent_black()
            })
            .bg(if picked {
                ink(0.09, cx)
            } else {
                ink(0.025, cx)
            })
            .when(!picked, |this| this.hover(move |style| style.bg(hover)))
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(ui(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if picked {
                        colors.text
                    } else {
                        colors.text.opacity(0.9)
                    })
                    .child(label),
            )
            .when(number <= 9, |this| {
                this.child(
                    div()
                        .flex_none()
                        .size(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .bg(if picked { ink(0.16, cx) } else { ink(0.05, cx) })
                        .text_size(ui(11.))
                        .text_color(if picked {
                            colors.text
                        } else {
                            colors.text_muted.opacity(0.6)
                        })
                        .child(number.to_string()),
                )
            })
    }

    fn render_question_text(&self, id: &str, text: &str, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let collapsible = text.lines().count() > QUESTION_COLLAPSED_LINES
            || text.chars().count() > QUESTION_COLLAPSE_CHARS;
        let expanded = self.expanded_questions.contains(id);
        let expanded_max_height = self
            .root_bounds
            .get()
            .map_or(px(QUESTION_EXPANDED_FALLBACK), |bounds| {
                bounds.size.height * QUESTION_EXPANDED_FRACTION
            });
        let toggle_group: SharedString = format!("agent-question-toggle-{id}").into();
        let toggle_id = id.to_string();
        v_flex()
            .mt(px(6.))
            .text_size(ui(15.))
            .line_height(px(QUESTION_LINE_HEIGHT))
            .font_weight(FontWeight::MEDIUM)
            .text_color(colors.text)
            // Character counts can't predict wrapping, so the text scrolls whatever its length.
            .child(
                div()
                    .id(SharedString::from(format!("agent-question-text-{id}")))
                    .max_h(if collapsible && !expanded {
                        px(QUESTION_LINE_HEIGHT * QUESTION_COLLAPSED_LINES as f32)
                    } else {
                        expanded_max_height
                    })
                    .overflow_y_scroll()
                    .child(text.to_string()),
            )
            .when(collapsible, |this| {
                this.child(
                    h_flex()
                        .id(SharedString::from(format!("agent-question-expand-{id}")))
                        .group(toggle_group.clone())
                        .mt(px(6.))
                        .gap(px(5.))
                        .text_size(ui(13.))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(colors.text_muted)
                        .cursor_pointer()
                        .hover(|style| style.text_color(colors.text))
                        .child(if expanded {
                            ui_text::text!("Show less")
                        } else {
                            ui_text::text!("Show all")
                        })
                        .child(
                            super::icon(
                                if expanded {
                                    IconName::AgentArrowUp
                                } else {
                                    IconName::AgentArrowDown
                                },
                                12.,
                            )
                            .text_color(colors.text_muted)
                            .group_hover(toggle_group, |style| style.text_color(colors.text)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded_questions.remove(&toggle_id) {
                                this.expanded_questions.insert(toggle_id.clone());
                            }
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_question_panel(
        &self,
        pending: &PendingQuestion,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let pending_id: SharedString = pending.id().to_string().into();
        let count = pending.questions.len();
        let page_index = self
            .question_pages
            .get(pending_id.as_ref())
            .copied()
            .unwrap_or(0)
            .min(count.saturating_sub(1));
        let Some(question) = pending.questions.get(page_index) else {
            return div().into_any_element();
        };
        let selected = self
            .selected_options
            .get(&question.id)
            .cloned()
            .unwrap_or_default();
        let typed_editor = self
            .answer_editors
            .get(&question.id)
            .map(|(editor, _)| editor.clone());
        let answer_editor = typed_editor.clone().filter(|_| question.options.is_empty());
        let options: Vec<AnyElement> = question
            .options
            .iter()
            .enumerate()
            .map(|(position, option)| {
                let picked = selected.contains(option);
                let pending_id = pending_id.clone();
                let question_id = question.id.clone();
                let option = option.clone();
                let multi_select = question.multi_select;
                self.render_option_row(
                    format!("option-{}-{position}", question.id).into(),
                    position + 1,
                    option.clone().into_any_element(),
                    picked,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.pick_option(
                        pending_id.clone(),
                        question_id.clone(),
                        option.clone(),
                        multi_select,
                        count,
                        cx,
                    )
                }))
                .into_any_element()
            })
            .chain(
                typed_editor
                    .filter(|_| !question.options.is_empty())
                    .map(|editor| {
                        let typed = !editor.read(cx).text(cx).trim().is_empty()
                            && (question.multi_select || selected.is_empty());
                        let focus = editor.focus_handle(cx);
                        self.render_option_row(
                            format!("option-{}-typed", question.id).into(),
                            question.options.len() + 1,
                            editor.into_any_element(),
                            typed,
                            cx,
                        )
                        .cursor_text()
                        .on_click(move |_, window, cx| window.focus(&focus, cx))
                        .into_any_element()
                    }),
            )
            .collect();
        let answered = !self.answer_labels(question, cx).is_empty();
        let is_last_page = page_index + 1 >= count;
        let header = if question.header == agent_harness::QUESTION_HEADER {
            ui_text::SharedString::new_static(agent_harness::QUESTION_HEADER).to_string()
        } else {
            question.header.clone()
        };
        let muted_label = colors.text_muted.opacity(0.6);
        let back_hover = ink(0.06, cx);
        let options_max_height = self
            .root_bounds
            .get()
            .map_or(px(QUESTION_EXPANDED_FALLBACK), |bounds| {
                bounds.size.height * QUESTION_OPTIONS_FRACTION
            });
        let question_focus = self.question_focus.clone();
        let mut key_context = KeyContext::default();
        key_context.add("AgentQuestion");
        if AgentChatSettings::get_global(cx).send_with == AgentChatSendKey::ModifierEnter {
            key_context.add("send_with_modifier");
        }
        v_flex()
            .track_focus(&self.question_focus)
            .key_context(key_context)
            .w_full()
            .rounded(px(COMPOSER_RADIUS))
            .border_1()
            .border_color(colors.border)
            .bg(composer_surface(cx))
            .child(
                v_flex()
                    .px(px(16.))
                    .pt(px(16.))
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(ui(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(muted_label)
                                    .child(tracked_upper(&header)),
                            )
                            .when(count > 1, |this| {
                                this.child(
                                    div()
                                        .h(px(20.))
                                        .px(px(6.))
                                        .flex()
                                        .items_center()
                                        .rounded(px(6.))
                                        .bg(ink(0.06, cx))
                                        .text_size(ui(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(muted_label)
                                        .child(ui_text::text!(
                                            "{current} of {count}",
                                            current = page_index + 1,
                                            count = count
                                        )),
                                )
                            }),
                    )
                    .child(self.render_question_text(&question.id, &question.question, cx))
                    .when(question.multi_select, |this| {
                        this.child(
                            div()
                                .mt(px(4.))
                                .text_size(ui(12.))
                                .text_color(colors.text_muted.opacity(0.65))
                                .child(ui_text::text!("Select one or more options.")),
                        )
                    })
                    .child(
                        v_flex()
                            .id("agent-question-options")
                            .mt(px(12.))
                            .gap(px(4.))
                            .max_h(options_max_height)
                            .overflow_y_scroll()
                            .children(options),
                    )
                    .when_some(answer_editor, |this, editor| {
                        this.child(
                            div()
                                .mt(px(12.))
                                .border_t_1()
                                .border_color(hairline(0.06, cx))
                                .pt(px(12.))
                                .pb(px(4.))
                                .px(px(4.))
                                .child(editor),
                        )
                    }),
            )
            .child(
                h_flex()
                    .px(px(16.))
                    .pt(px(4.))
                    .pb(px(16.))
                    .justify_between()
                    .child(if page_index > 0 {
                        let pending_id = pending_id.clone();
                        div()
                            .id("agent-question-back")
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(px(8.))
                            .cursor_pointer()
                            .text_size(ui(13.))
                            .text_color(colors.text_muted)
                            .hover(move |style| style.bg(back_hover).text_color(colors.text))
                            .child(ui_text::text!("Back"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.question_pages
                                    .insert(pending_id.to_string(), page_index - 1);
                                cx.notify();
                            }))
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("agent-question-stop")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(8.))
                                    .cursor_pointer()
                                    .text_size(ui(13.))
                                    .text_color(colors.text_muted)
                                    .hover(move |style| {
                                        style.bg(back_hover).text_color(colors.text)
                                    })
                                    .tooltip(move |_, cx| {
                                        Tooltip::for_action_in(
                                            ui_text::text!("Stop"),
                                            &Stop,
                                            &question_focus,
                                            cx,
                                        )
                                    })
                                    .child(ui_text::text!("Stop"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.stop(&Stop, window, cx)
                                    })),
                            )
                            .child({
                                div()
                                    .id("agent-question-next")
                                    .px(px(16.))
                                    .py(px(6.))
                                    .rounded(px(8.))
                                    .bg(colors.text)
                                    .text_size(ui(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(page(cx))
                                    .when(!answered, |this| this.opacity(0.4))
                                    .when(answered, |this| {
                                        this.cursor_pointer()
                                            .hover(|style| style.opacity(0.9))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.advance_question(
                                                    &pending_id,
                                                    page_index,
                                                    count,
                                                    cx,
                                                )
                                            }))
                                    })
                                    .child(if is_last_page {
                                        ui_text::text!("Submit")
                                    } else {
                                        ui_text::text!("Next")
                                    })
                            }),
                    ),
            )
            .into_any_element()
    }
}
